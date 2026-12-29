//! Outputs: mode/scale selection, frame rendering through wlr_scene, and the
//! output-management / output-power protocols (wlr-randr, wlopm).

use crate::ffi::*;
use crate::listener::{Listeners, list_iter};
use crate::{T_BACKDROP, layer, menu, perf, srv, view, workspace};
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
    ls: Listeners,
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
            ls: Listeners::default(),
        }));
        s.outputs.push(o);

        (*o).ls.add(&mut (*wlr).events.frame, move |_| {
            let _t = perf::span("output.frame");
            {
                let _t = perf::span("scene.commit");
                wlr_scene_output_commit((*o).scene_output, std::ptr::null());
            }
            let mut now = crate::now();
            wlr_scene_output_send_frame_done((*o).scene_output, &mut now);
        });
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
    unsafe { (*o).ls.unlink_all() };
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
