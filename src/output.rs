//! Outputs: mode/scale selection, frame rendering through wlr_scene, and the
//! output-management / output-power protocols (wlr-randr, wlopm).

use crate::ffi::*;
use crate::listener::{Listeners, list_iter};
use crate::{T_BACKDROP, capture, layer, menu, perf, srv, view, workspace};
use std::mem::offset_of;
use std::ptr::null_mut;

const BACKDROP: [f32; 4] = [0.12, 0.12, 0.12, 1.0];

pub struct Output {
    pub wlr: *mut wlr_output,
    pub scene_output: *mut wlr_scene_output,
    pub full: wlr_box,
    pub usable: wlr_box,
    pub layers: Vec<*mut layer::LayerSurface>,
    backdrop: *mut wlr_scene_rect,
    pace: Pace,
    /// Goes off when it is time to composite.
    timer: *mut wl_event_source,
    waiting: bool,
    ls: Listeners,
}

/// When to composite. A frame put together right after a vblank shows only what
/// clients drew before it, a whole refresh later. One put together shortly
/// before the next vblank also shows what they drew in response to the last.
/// All times are in nanoseconds.
struct Pace {
    /// When the last frame appeared, and the time between frames (0 if not known).
    vblank: u64,
    refresh: u64,
    /// The vblank the last frame was meant for, or 0 if it did not wait.
    aim: u64,
    /// How often the time left for compositing is doubled, because frames came too late.
    step: u32,
    /// How many frames to stay there, and how many are left.
    hold: u32,
    left: u32,
}

/// Time left for compositing.
const LEAD: u64 = 5_000_000;
const HOLD_MIN: u32 = 64;
const HOLD_MAX: u32 = 4096;

impl Pace {
    const fn new() -> Pace {
        Pace {
            vblank: 0,
            refresh: 0,
            aim: 0,
            step: 0,
            hold: HOLD_MIN,
            left: HOLD_MIN,
        }
    }

    /// How many milliseconds to wait at `now`, if at all.
    fn wait(&self, now: u64) -> Option<i32> {
        let due = (self.vblank + self.refresh).checked_sub(LEAD << self.step)?;
        let ms = due.saturating_sub(now) / 1_000_000;
        (self.refresh > 0 && ms > 0).then_some(ms as i32)
    }

    /// A frame appeared at `vblank`.
    fn shown(&mut self, vblank: u64, refresh: u64) {
        let late = self.aim > 0 && vblank > self.aim + refresh / 2;
        (self.vblank, self.refresh, self.aim) = (vblank, refresh, 0);
        if late {
            if LEAD << self.step < refresh {
                self.step += 1;
            }
            self.hold = (self.hold * 2).min(HOLD_MAX);
            self.left = self.hold;
            return;
        }
        self.left -= 1;
        if self.left == 0 {
            if self.step > 0 {
                self.step -= 1;
            } else {
                self.hold = (self.hold / 2).max(HOLD_MIN);
            }
            self.left = self.hold;
        }
    }
}

fn nsec(t: &timespec) -> u64 {
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// Scale from the panel's pixel density: 110 DPI per 1.0, in quarter steps.
fn auto_scale(o: *mut wlr_output, width_px: i32) -> f64 {
    let mm = unsafe { (*o).phys_width };
    if mm <= 0 || width_px <= 0 {
        return 1.0;
    }
    let dpi = width_px as f64 / (mm as f64 / 25.4);
    ((dpi / 110.0) * 4.0).round().clamp(4.0, 12.0) / 4.0
}

pub fn find(wlr: *mut wlr_output) -> *mut Output {
    srv()
        .outputs
        .iter()
        .copied()
        .find(|&o| unsafe { (*o).wlr } == wlr)
        .unwrap_or(null_mut())
}

/// Whether `o` still exists and is turned on.
pub fn is_on(o: *mut Output) -> bool {
    let s = srv();
    s.outputs.contains(&o) && unsafe { !wlr_output_layout_get(s.output_layout, (*o).wlr).is_null() }
}

/// Move windows whose output is gone or turned off to one that is on. With none
/// on, they have no output until this runs again.
fn reassign_windows() {
    let s = srv();
    let on = s.outputs.iter().copied().find(|&o| is_on(o)).unwrap_or(null_mut());
    for &v in &s.views {
        if !is_on(unsafe { (*v).output }) {
            view::set_output(v, on);
        }
    }
}

/// The output under the cursor, or any output.
pub fn at_cursor() -> *mut Output {
    let s = srv();
    let wlr = unsafe { wlr_output_layout_output_at(s.output_layout, (*s.cursor).x, (*s.cursor).y) };
    let o = find(wlr);
    if o.is_null() {
        s.outputs.first().copied().unwrap_or(null_mut())
    } else {
        o
    }
}

/// Recompute the usable area of `o` from its layer surfaces and re-place its windows.
pub fn arrange(o: *mut Output) {
    let _t = perf::span("output.arrange");
    let s = srv();
    unsafe {
        let mut full = wlr_box::default();
        wlr_output_layout_get_box(s.output_layout, (*o).wlr, &mut full);
        (*o).full = full;
        wlr_scene_node_set_position(&mut (*(*o).backdrop).node, full.x, full.y);
        wlr_scene_rect_set_size((*o).backdrop, full.width, full.height);

        let mut usable = full;
        for exclusive in [true, false] {
            for lay in [3u32, 2, 1, 0] {
                for &l in &(*o).layers {
                    let w = (*l).wlr;
                    if !(*w).initialized || (*w).current.layer != lay || ((*w).current.exclusive_zone > 0) != exclusive
                    {
                        continue;
                    }
                    wlr_scene_layer_surface_v1_configure((*l).scene, &full, &mut usable);
                }
            }
        }
        (*o).usable = usable;
    }
    for &v in &s.views.clone() {
        if unsafe { (*v).output } == o {
            view::place(v);
        }
    }
}

pub fn arrange_all() {
    menu::close();
    for o in srv().outputs.clone() {
        arrange(o);
    }
}

/// Tell output-management clients (wlr-randr) about the current state.
fn publish_config() {
    let s = srv();
    unsafe {
        let config = wlr_output_configuration_v1_create();
        for &o in &s.outputs {
            let head = wlr_output_configuration_head_v1_create(config, (*o).wlr);
            let mut b = wlr_box::default();
            wlr_output_layout_get_box(s.output_layout, (*o).wlr, &mut b);
            (*head).state.x = b.x;
            (*head).state.y = b.y;
        }
        wlr_output_manager_v1_set_configuration(s.output_mgr, config);
    }
}

unsafe fn apply_config(config: *mut wlr_output_configuration_v1, test_only: bool) {
    let s = srv();
    unsafe {
        let mut len = 0usize;
        let states = wlr_output_configuration_v1_build_state(config, &mut len);
        if !states.is_null() && !test_only {
            for i in 0..len {
                let st = &(*states.add(i)).base;
                if st.committed & wlr_output_state_field_WLR_OUTPUT_STATE_SCALE != 0 {
                    s.cursor_theme.add_scale(st.scale);
                }
            }
        }
        let ok = !states.is_null()
            && if test_only {
                wlr_backend_test(s.backend, states, len)
            } else {
                wlr_backend_commit(s.backend, states, len)
            };
        if !states.is_null() {
            for i in 0..len {
                wlr_output_state_finish(&mut (*states.add(i)).base);
            }
            libc::free(states as *mut _);
        }
        if ok && !test_only {
            let off = offset_of!(wlr_output_configuration_head_v1, link);
            for head in list_iter::<wlr_output_configuration_head_v1>(&mut (*config).heads, off) {
                let st = &(*head).state;
                let o = find(st.output);
                if st.enabled {
                    let lo = wlr_output_layout_add(s.output_layout, st.output, st.x, st.y);
                    if !o.is_null() {
                        wlr_scene_output_layout_add_output(s.scene_layout, lo, (*o).scene_output);
                    }
                } else {
                    wlr_output_layout_remove(s.output_layout, st.output);
                }
            }
            reassign_windows();
        }
        if ok {
            wlr_output_configuration_v1_send_succeeded(config);
        } else {
            wlr_output_configuration_v1_send_failed(config);
        }
        wlr_output_configuration_v1_destroy(config);
    }
    if !test_only {
        arrange_all();
        publish_config();
    }
}

unsafe fn composite(o: *mut Output) {
    let _t = perf::span("scene.commit");
    unsafe { wlr_scene_output_commit((*o).scene_output, std::ptr::null()) };
}

/// The next vblank is near.
unsafe extern "C" fn due(o: *mut libc::c_void) -> i32 {
    unsafe {
        let o = o as *mut Output;
        (*o).waiting = false;
        if (*(*o).wlr).enabled && wlr_scene_output_needs_frame((*o).scene_output) {
            (*o).pace.aim = (*o).pace.vblank + (*o).pace.refresh;
            composite(o);
        }
    }
    0
}

unsafe extern "C" fn frame_done(o: *mut libc::c_void) {
    let o = o as *mut Output;
    // It may be gone by now.
    if srv().outputs.contains(&o) {
        unsafe { wlr_scene_output_send_frame_done((*o).scene_output, &mut crate::now()) };
    }
}

fn new_output(wlr: *mut wlr_output) {
    let s = srv();
    unsafe {
        wlr_output_init_render(wlr, s.allocator, s.renderer);

        let mut st = wlr_output_state::default();
        wlr_output_state_init(&mut st);
        wlr_output_state_set_enabled(&mut st, true);
        let mode = wlr_output_preferred_mode(wlr);
        let width = if mode.is_null() { (*wlr).width } else { (*mode).width };
        if !mode.is_null() {
            wlr_output_state_set_mode(&mut st, mode);
        }
        let scale = s.cfg.scale.unwrap_or_else(|| auto_scale(wlr, width));
        wlr_output_state_set_scale(&mut st, scale as f32);
        wlr_output_commit_state(wlr, &st);
        wlr_output_state_finish(&mut st);

        let backdrop = wlr_scene_rect_create(s.trees[T_BACKDROP], 0, 0, BACKDROP.as_ptr());
        let o = Box::into_raw(Box::new(Output {
            wlr,
            scene_output: wlr_scene_output_create(s.scene, wlr),
            full: wlr_box::default(),
            usable: wlr_box::default(),
            layers: Vec::new(),
            backdrop,
            pace: Pace::new(),
            timer: null_mut(),
            waiting: false,
            ls: Listeners::default(),
        }));
        s.outputs.push(o);

        (*o).timer = wl_event_loop_add_timer(s.event_loop, Some(due), o as *mut _);
        (*o).ls.add(&mut (*wlr).events.present, move |data| {
            let ev = &*(data as *mut wlr_output_event_present);
            if ev.presented {
                // Without a vblank to aim for, there is no point in waiting.
                let vsync = ev.flags & wlr_output_present_flag_WLR_OUTPUT_PRESENT_VSYNC != 0;
                let refresh = if vsync { ev.refresh as u64 } else { 0 };
                (*o).pace.shown(nsec(&ev.when), refresh);
            }
        });
        (*o).ls.add(&mut (*wlr).events.frame, move |_| {
            if (*o).waiting {
                return;
            }
            let _t = perf::span("output.frame");
            let resized = view::resize_for_frame(o);
            let mut now = crate::now();
            if let Some(ms) = (*o).pace.wait(nsec(&now)) {
                (*o).waiting = true;
                wl_event_source_timer_update((*o).timer, ms);
            } else {
                composite(o);
                now = crate::now();
            }
            if resized {
                // wlroots sends the new size when idle. It has to come first: a client
                // may draw as soon as it is told that the frame is done.
                wl_event_loop_add_idle(srv().event_loop, Some(frame_done), o as *mut _);
            } else {
                wlr_scene_output_send_frame_done((*o).scene_output, &mut now);
            }
        });
        (*o).ls
            .add(&mut (*wlr).events.commit, |data| capture::committed(data as _));
        (*o).ls.add(&mut (*wlr).events.request_state, move |data| {
            let ev = data as *mut wlr_output_event_request_state;
            wlr_output_commit_state((*o).wlr, (*ev).state);
            arrange(o);
        });
        (*o).ls.add(&mut (*wlr).events.destroy, move |_| destroy(o));

        s.cursor_theme.add_scale((*wlr).scale);
        let lo = wlr_output_layout_add_auto(s.output_layout, wlr);
        wlr_scene_output_layout_add_output(s.scene_layout, lo, (*o).scene_output);
        workspace::output_added(wlr);
    }
    reassign_windows();
    arrange_all();
    publish_config();
}

fn destroy(o: *mut Output) {
    let s = srv();
    unsafe {
        (*o).ls.unlink_all();
        wl_event_source_remove((*o).timer);
        for l in (*o).layers.clone() {
            wlr_layer_surface_v1_destroy((*l).wlr);
        }
        wlr_scene_node_destroy(&mut (*(*o).backdrop).node);
        s.outputs.retain(|&x| x != o);
        reassign_windows();
        crate::defer_drop(Box::from_raw(o));
    }
    arrange_all();
    publish_config();
}

/// Stop listening to `o` (at exit, before the backend is destroyed).
pub fn forget(o: *mut Output) {
    unsafe {
        (*o).ls.unlink_all();
        wl_event_source_remove((*o).timer);
    }
}

pub fn init() {
    let s = srv();
    unsafe {
        s.ls.add(&mut (*s.backend).events.new_output, |data| {
            new_output(data as *mut wlr_output)
        });
        s.ls.add(&mut (*s.output_layout).events.change, |_| arrange_all());
        s.ls.add(&mut (*s.output_mgr).events.apply, |data| apply_config(data as _, false));
        s.ls.add(&mut (*s.output_mgr).events.test, |data| apply_config(data as _, true));

        let power = wlr_output_power_manager_v1_create(s.display);
        s.ls.add(&mut (*power).events.set_mode, |data| {
            let ev = data as *mut wlr_output_power_v1_set_mode_event;
            let mut st = wlr_output_state::default();
            wlr_output_state_init(&mut st);
            wlr_output_state_set_enabled(
                &mut st,
                (*ev).mode == zwlr_output_power_v1_mode_ZWLR_OUTPUT_POWER_V1_MODE_ON,
            );
            wlr_output_commit_state((*ev).output, &st);
            wlr_output_state_finish(&mut st);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::Pace;

    const HZ60: u64 = 16_666_667;
    const HZ360: u64 = 2_777_778;

    /// Show a frame that was composited in time, or a refresh too late.
    fn frame(p: &mut Pace, late: bool) {
        let next = p.vblank + p.refresh;
        if p.wait(p.vblank).is_some() {
            p.aim = next;
        }
        p.shown(if late { next + p.refresh } else { next }, p.refresh);
    }

    fn paced(refresh: u64) -> Pace {
        let mut p = Pace::new();
        p.shown(1_000 * refresh, refresh);
        p
    }

    #[test]
    fn waits_for_part_of_a_refresh() {
        let p = paced(HZ60);
        let ms = p.wait(p.vblank).unwrap() as u64;
        assert!(ms > 0 && ms * 1_000_000 < HZ60);
        // Less if some of it has passed, and not at all close to the vblank or after it.
        assert!((p.wait(p.vblank + 3_000_000).unwrap() as u64) < ms);
        assert_eq!(p.wait(p.vblank + HZ60 - 1), None);
        assert_eq!(p.wait(p.vblank + 100 * HZ60), None);
    }

    #[test]
    fn does_not_wait_without_time_or_a_vblank() {
        assert_eq!(Pace::new().wait(5), None);
        assert_eq!(paced(0).wait(5), None);
        let p = paced(HZ360);
        assert_eq!(p.wait(p.vblank), None);
    }

    #[test]
    fn late_frames_leave_more_time_until_there_is_no_wait() {
        let mut p = paced(HZ60);
        let mut last = p.wait(p.vblank);
        while let Some(ms) = last {
            frame(&mut p, true);
            last = p.wait(p.vblank);
            assert!(last.is_none_or(|l| l < ms));
        }
        // Frames that did not wait cannot be too late.
        let step = p.step;
        frame(&mut p, true);
        assert_eq!(p.step, step);
    }

    #[test]
    fn waits_again_later_but_ever_more_rarely_if_that_fails() {
        let frames_until_wait = |p: &mut Pace| {
            let mut n = 0;
            while p.wait(p.vblank).is_none() {
                frame(p, false);
                n += 1;
            }
            n
        };
        let mut p = paced(HZ60);
        let mut last = 0;
        for _ in 0..3 {
            while p.wait(p.vblank).is_some() {
                frame(&mut p, true);
            }
            let n = frames_until_wait(&mut p);
            assert!(n > last);
            last = n;
        }
    }
}
