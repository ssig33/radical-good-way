//! Keyboard, pointer, seat and the fixed key bindings.
//!
//! Super+q       close window
//! Super+f       fullscreen
//! Super+Left / Super+Right   left / right half
//! Super+Up                   maximize
//! Super+Down                 restore, or minimize a normal window
//! Alt+Tab, Super+Tab         select the next window; releasing Alt / Super focuses it
//! Super+1..9, Super+0        show workspace 1..10
//! Super+Shift+1..9, 0        send the focused window to workspace 1..10
//! Super+left / right drag    move / resize
//! Right click on a frame     window menu
//! Ctrl+Alt+F1..F12           switch VT
//! Super+Shift+e              quit
//!
//! Keys that run commands come from `bind` lines in the config.

use crate::ffi::*;
use crate::listener::Listeners;
use crate::{T_DRAG, Tag, config, deco, ime, layer, menu, perf, spawn, srv, switcher, view, workspace};
use std::ffi::{CStr, c_void};
use std::ptr::null_mut;

/// What is under a layout point.
pub enum Hit {
    None,
    /// A client surface, with surface-local coordinates and what it belongs to.
    Surface(*mut wlr_surface, f64, f64, Owner),
    /// Our own window frame.
    Frame(*mut view::View, view::Region),
}

pub enum Owner {
    None,
    View(*mut view::View),
    Layer(*mut layer::LayerSurface),
}

fn owner_of(node: *mut wlr_scene_node) -> Owner {
    let mut n = node;
    unsafe {
        while !n.is_null() {
            let d = (*n).data;
            if !d.is_null() {
                return match *(d as *const Tag) {
                    Tag::View => Owner::View(d as *mut view::View),
                    Tag::Layer => Owner::Layer(d as *mut layer::LayerSurface),
                };
            }
            n = if (*n).parent.is_null() {
                null_mut()
            } else {
                &mut (*(*n).parent).node
            };
        }
    }
    Owner::None
}

pub fn at(lx: f64, ly: f64) -> Hit {
    let s = srv();
    unsafe {
        let (mut sx, mut sy) = (0.0, 0.0);
        let node = wlr_scene_node_at(&mut (*s.scene).tree.node, lx, ly, &mut sx, &mut sy);
        let owner = if node.is_null() { Owner::None } else { owner_of(node) };
        // The invisible resize margin of a window wins over windows below it.
        let below = |v: *mut view::View| s.views.iter().position(|&x| x == v);
        if let Some((fv, r)) = view::frame_at(lx, ly) {
            let covered = match owner {
                Owner::Layer(_) => true,
                Owner::View(v) => v != fv && below(v) < below(fv),
                Owner::None => false,
            };
            if !covered {
                return Hit::Frame(fv, r);
            }
        }
        if node.is_null() {
            return Hit::None;
        }
        if (*node).type_ == wlr_scene_node_type_WLR_SCENE_NODE_BUFFER {
            let ss = wlr_scene_surface_try_from_buffer(wlr_scene_buffer_from_node(node));
            if !ss.is_null() {
                return Hit::Surface((*ss).surface, sx, sy, owner);
            }
        }
        match owner {
            Owner::View(v) => Hit::Frame(v, view::region(v, lx, ly)),
            _ => Hit::None,
        }
    }
}

pub fn keyboard_enter(surface: *mut wlr_surface) {
    let s = srv();
    unsafe {
        if surface.is_null() {
            return;
        }
        let kb = wlr_seat_get_keyboard(s.seat);
        if kb.is_null() {
            wlr_seat_keyboard_notify_enter(s.seat, surface, std::ptr::null(), 0, std::ptr::null());
        } else {
            wlr_seat_keyboard_notify_enter(
                s.seat,
                surface,
                (*kb).keycodes.as_ptr(),
                (*kb).num_keycodes,
                &(*kb).modifiers,
            );
        }
    }
    ime::focus_changed(surface);
}

pub fn keyboard_clear() {
    unsafe { wlr_seat_keyboard_notify_clear_focus(srv().seat) };
    ime::focus_changed(null_mut());
}

fn set_cursor(name: &'static str) {
    let s = srv();
    if s.cursor_name != name {
        let c = std::ffi::CString::new(name).unwrap();
        s.cursor_theme.show(s.cursor, &c);
        s.cursor_name = name;
    }
}

fn edge_cursor(e: u32) -> &'static str {
    const T: u32 = wlr_edges_WLR_EDGE_TOP;
    const B: u32 = wlr_edges_WLR_EDGE_BOTTOM;
    const L: u32 = wlr_edges_WLR_EDGE_LEFT;
    const R: u32 = wlr_edges_WLR_EDGE_RIGHT;
    match e {
        x if x == T | L => "nw-resize",
        x if x == T | R => "ne-resize",
        x if x == B | L => "sw-resize",
        x if x == B | R => "se-resize",
        T => "n-resize",
        B => "s-resize",
        L => "w-resize",
        R => "e-resize",
        _ => "default",
    }
}

fn set_hovered(v: *mut view::View, b: Option<deco::Button>) {
    let s = srv();
    if s.hovered != v && !s.hovered.is_null() {
        view::set_hover(s.hovered, None);
    }
    s.hovered = if b.is_some() { v } else { null_mut() };
    if !v.is_null() {
        view::set_hover(v, b);
    }
}

fn motion(time: u32) {
    let s = srv();
    unsafe {
        let (cx, cy) = ((*s.cursor).x, (*s.cursor).y);
        if !s.drag_icon.is_null() {
            wlr_scene_node_set_position(&mut (*s.drag_icon).node, cx as i32, cy as i32);
        }
        if s.grab.is_some() {
            view::grab_motion();
            return;
        }
        if menu::motion(cx, cy) {
            set_hovered(null_mut(), None);
            set_cursor("default");
            // A client that saw a button go down gets to see it go up.
            if (*s.seat).pointer_state.button_count == 0 {
                wlr_seat_pointer_clear_focus(s.seat);
            }
            return;
        }
        match at(cx, cy) {
            Hit::Surface(surface, sx, sy, _) => {
                set_hovered(null_mut(), None);
                wlr_seat_pointer_notify_enter(s.seat, surface, sx, sy);
                wlr_seat_pointer_notify_motion(s.seat, time, sx, sy);
            }
            Hit::Frame(v, r) => {
                wlr_seat_pointer_clear_focus(s.seat);
                match r {
                    view::Region::Edge(e) => {
                        set_hovered(null_mut(), None);
                        set_cursor(edge_cursor(e));
                    }
                    view::Region::Button(b) => {
                        set_hovered(v, Some(b));
                        set_cursor("default");
                    }
                    _ => {
                        set_hovered(null_mut(), None);
                        set_cursor("default");
                    }
                }
            }
            Hit::None => {
                set_hovered(null_mut(), None);
                set_cursor("default");
                wlr_seat_pointer_clear_focus(s.seat);
            }
        }
    }
}

/// Re-evaluate what the pointer is over after windows changed.
pub fn refresh_pointer() {
    motion(crate::now_msec());
}

fn activity() {
    let s = srv();
    unsafe { wlr_idle_notifier_v1_notify_activity(s.idle_notifier, s.seat) };
}

fn binding(kb: *mut wlr_keyboard, sym: u32, mods: u32) -> bool {
    let s = srv();
    let logo = mods & wlr_keyboard_modifier_WLR_MODIFIER_LOGO != 0;
    let shift = mods & wlr_keyboard_modifier_WLR_MODIFIER_SHIFT != 0;
    let alt = mods & wlr_keyboard_modifier_WLR_MODIFIER_ALT != 0;
    let focused = s.focused;
    let lower = config::lower(sym);

    if (XKB_KEY_XF86Switch_VT_1..=XKB_KEY_XF86Switch_VT_12).contains(&sym) {
        if !s.session.is_null() {
            unsafe { wlr_session_change_vt(s.session, sym - XKB_KEY_XF86Switch_VT_1 + 1) };
        }
        return true;
    }
    if let Some(b) = s
        .cfg
        .binds
        .iter()
        .find(|b| b.sym == lower && b.mods == mods & config::BIND_MODS)
    {
        spawn(&b.cmd);
        return true;
    }
    match lower {
        XKB_KEY_Tab if alt => switcher::next(kb, wlr_keyboard_modifier_WLR_MODIFIER_ALT),
        XKB_KEY_Tab if logo => switcher::next(kb, wlr_keyboard_modifier_WLR_MODIFIER_LOGO),
        _ if !logo => return false,
        XKB_KEY_e if shift => unsafe { wl_display_terminate(s.display) },
        XKB_KEY_q if !focused.is_null() => view::close(focused),
        XKB_KEY_f if !focused.is_null() => view::toggle_fullscreen(focused),
        XKB_KEY_Left if !focused.is_null() => view::set_mode(focused, view::Mode::Left),
        XKB_KEY_Right if !focused.is_null() => view::set_mode(focused, view::Mode::Right),
        XKB_KEY_Up if !focused.is_null() => view::set_mode(focused, view::Mode::Max),
        XKB_KEY_Down if !focused.is_null() => view::restore_or_minimize(focused),
        _ => return false,
    }
    true
}

/// Super+digit shows a workspace; Super+Shift+digit sends the focused window there.
fn workspace_key(keycode: u32, mods: u32) -> bool {
    const LOGO: u32 = wlr_keyboard_modifier_WLR_MODIFIER_LOGO;
    const LOGO_SHIFT: u32 = LOGO | wlr_keyboard_modifier_WLR_MODIFIER_SHIFT;
    let s = srv();
    let Some(n) = workspace::of_keycode(keycode) else {
        return false;
    };
    if n >= s.workspaces.list.len() {
        return false;
    }
    match mods & config::BIND_MODS {
        LOGO => workspace::switch(n),
        LOGO_SHIFT if !s.focused.is_null() => view::send_to_workspace(s.focused, n),
        LOGO_SHIFT => {}
        _ => return false,
    }
    true
}

pub const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const DOUBLE_CLICK_MS: u32 = 400;

/// How long after a right click on a panel an activation counts as caused by it.
const PANEL_CLICK_MS: u32 = 500;

/// Whether a panel was just right-clicked. True once per click.
pub fn take_panel_right_click() -> bool {
    let t = srv().panel_click.take();
    t.is_some_and(|t| crate::now_msec().wrapping_sub(t) < PANEL_CLICK_MS)
}

/// The button behind a client's request to move or resize its window: the first
/// one held that clients know of.
pub fn client_button() -> Option<u32> {
    let p = unsafe { &(*srv().seat).pointer_state };
    (p.button_count > 0).then(|| p.buttons[0].button)
}

/// Handle a pointer button ourselves. Returns true if clients must not see it.
fn button(time: u32, btn: u32, state: u32) -> bool {
    let s = srv();
    unsafe {
        let (cx, cy) = ((*s.cursor).x, (*s.cursor).y);
        if state != wl_pointer_button_state_WL_POINTER_BUTTON_STATE_PRESSED {
            if view::grab_ends_with(btn) {
                view::end_grab();
                refresh_pointer();
            }
            if btn == BTN_LEFT
                && let Some((v, b)) = s.pressed.take()
                && let Hit::Frame(hv, view::Region::Button(hb)) = at(cx, cy)
                && hv == v
                && hb == b
            {
                view::press_button(v, b);
            }
            menu::release(btn, cx, cy);
            if btn == BTN_RIGHT && s.panel_click.is_some() {
                s.panel_click = Some(crate::now_msec());
            }
            // A release reaches clients only if its press did.
            let eaten = s.eaten_buttons.iter().position(|&b| b == btn);
            if let Some(i) = eaten {
                s.eaten_buttons.swap_remove(i);
            }
            return eaten.is_some();
        }

        s.panel_click = None;
        switcher::cancel();
        if menu::press(btn, cx, cy) {
            s.eaten_buttons.push(btn);
            return true;
        }
        let hit = at(cx, cy);
        let kb = wlr_seat_get_keyboard(s.seat);
        let logo = !kb.is_null() && wlr_keyboard_get_modifiers(kb) & wlr_keyboard_modifier_WLR_MODIFIER_LOGO != 0;

        // Super+drag moves (left button) or resizes (right button) any managed window.
        let target = match hit {
            Hit::Surface(_, _, _, Owner::View(v)) | Hit::Frame(v, _) if !view::is_unmanaged(v) => v,
            _ => null_mut(),
        };
        if logo && !target.is_null() && (btn == BTN_LEFT || btn == BTN_RIGHT) {
            view::focus(target);
            let edges = if btn == BTN_LEFT {
                0
            } else {
                view::nearest_edges(target, cx, cy)
            };
            view::start_grab(target, edges, Some(btn));
            s.eaten_buttons.push(btn);
            return true;
        }

        match hit {
            Hit::Surface(_, _, _, Owner::View(v)) => {
                if !layer::exclusive_focus() {
                    view::focus(v);
                }
                false
            }
            Hit::Surface(_, _, _, Owner::Layer(l)) => {
                if btn == BTN_RIGHT {
                    s.panel_click = Some(crate::now_msec());
                }
                if (*(*l).wlr).current.keyboard_interactive
                    == zwlr_layer_surface_v1_keyboard_interactivity_ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_ON_DEMAND
                {
                    layer::focus(l);
                }
                false
            }
            Hit::Frame(v, r) => {
                view::focus(v);
                if btn == BTN_LEFT {
                    match r {
                        view::Region::Title => {
                            let (t0, v0) = s.last_title_click;
                            if v0 == v && time.wrapping_sub(t0) < DOUBLE_CLICK_MS {
                                s.last_title_click = (0, null_mut());
                                view::toggle_maximize(v);
                            } else {
                                s.last_title_click = (time, v);
                                view::start_grab(v, 0, Some(btn));
                            }
                        }
                        view::Region::Button(b) => s.pressed = Some((v, b)),
                        view::Region::Edge(e) => view::start_grab(v, e, Some(btn)),
                        view::Region::None => {}
                    }
                } else if btn == BTN_RIGHT {
                    menu::open(v);
                }
                s.eaten_buttons.push(btn);
                true
            }
            _ => false,
        }
    }
}

/// Virtual keyboards bring their own keymap; physical ones get the one from the environment.
fn new_keyboard(dev: *mut wlr_input_device, physical: bool) {
    let s = srv();
    unsafe {
        let kb = wlr_keyboard_from_input_device(dev);
        if physical {
            if s.keymap.is_null() {
                // Layout and options come from XKB_DEFAULT_* in the environment.
                let ctx = xkb_context_new(xkb_context_flags_XKB_CONTEXT_NO_FLAGS);
                s.keymap = xkb_keymap_new_from_names(
                    ctx,
                    std::ptr::null(),
                    xkb_keymap_compile_flags_XKB_KEYMAP_COMPILE_NO_FLAGS,
                );
                xkb_context_unref(ctx);
            }
            wlr_keyboard_set_keymap(kb, s.keymap);
            wlr_keyboard_set_repeat_info(kb, 25, 600);
        }

        let ls = Box::into_raw(Box::new(Listeners::default()));
        (*ls).add(&mut (*kb).events.modifiers, move |_| {
            let s = srv();
            switcher::modifiers_changed(kb);
            let grab = ime::keyboard_grab(kb);
            if !grab.is_null() {
                wlr_input_method_keyboard_grab_v2_set_keyboard(grab, kb);
                wlr_input_method_keyboard_grab_v2_send_modifiers(grab, &mut (*kb).modifiers);
                return;
            }
            if !ime::is_im_keyboard(kb) {
                wlr_seat_set_keyboard(s.seat, kb);
            }
            wlr_seat_keyboard_notify_modifiers(s.seat, &(*kb).modifiers);
        });
        (*ls).add(&mut (*kb).events.key, move |data| {
            let _t = perf::span("input.key");
            let s = srv();
            activity();
            let ev = data as *mut wlr_keyboard_key_event;
            let mut handled = false;
            let pressed = (*ev).state == wl_keyboard_key_state_WL_KEYBOARD_KEY_STATE_PRESSED;
            if pressed {
                let mods = wlr_keyboard_get_modifiers(kb);
                let mut syms: *const xkb_keysym_t = std::ptr::null();
                let n = xkb_state_key_get_syms((*kb).xkb_state, (*ev).keycode + 8, &mut syms);
                let syms: Vec<u32> = (0..n.max(0) as usize).map(|i| *syms.add(i)).collect();
                // Any key closes the window menu; Escape does nothing else.
                if s.menu.is_some() {
                    menu::close();
                    refresh_pointer();
                    handled = syms.contains(&XKB_KEY_Escape);
                }
                if !handled {
                    for &sym in &syms {
                        handled |= binding(kb, sym, mods);
                    }
                }
                if !handled {
                    handled = workspace_key((*ev).keycode, mods);
                }
            }
            if handled {
                return;
            }
            // While the input method grabs the keyboard, keys go to it instead of the client.
            let grab = ime::keyboard_grab(kb);
            if !grab.is_null() {
                wlr_input_method_keyboard_grab_v2_set_keyboard(grab, kb);
                wlr_input_method_keyboard_grab_v2_send_key(grab, (*ev).time_msec, (*ev).keycode, (*ev).state);
                return;
            }
            // A release reaches clients only if its press did.
            let key = (*ev).keycode;
            if pressed {
                s.client_keys.push(key);
            } else if let Some(i) = s.client_keys.iter().position(|&k| k == key) {
                s.client_keys.swap_remove(i);
            } else {
                return;
            }
            if !ime::is_im_keyboard(kb) {
                wlr_seat_set_keyboard(s.seat, kb);
            }
            wlr_seat_keyboard_notify_key(s.seat, (*ev).time_msec, (*ev).keycode, (*ev).state);
        });
        (*ls).add(&mut (*dev).events.destroy, move |_| {
            let s = srv();
            s.keyboards -= 1;
            switcher::keyboard_destroyed(kb);
            update_caps();
            (*ls).unlink_all();
            crate::defer_drop(Box::from_raw(ls));
        });
        if !ime::is_im_keyboard(kb) {
            wlr_seat_set_keyboard(s.seat, kb);
        }
        s.keyboards += 1;
    }
}

fn update_caps() {
    let s = srv();
    let mut caps = wl_seat_capability_WL_SEAT_CAPABILITY_POINTER;
    if s.keyboards > 0 {
        caps |= wl_seat_capability_WL_SEAT_CAPABILITY_KEYBOARD;
    }
    unsafe { wlr_seat_set_capabilities(s.seat, caps) };
}

pub fn init() {
    let s = srv();
    unsafe {
        s.ls.add(&mut (*s.backend).events.new_input, |data| {
            let dev = data as *mut wlr_input_device;
            let s = srv();
            match (*dev).type_ {
                wlr_input_device_type_WLR_INPUT_DEVICE_KEYBOARD => new_keyboard(dev, true),
                wlr_input_device_type_WLR_INPUT_DEVICE_POINTER => {
                    if wlr_input_device_is_libinput(dev) {
                        libinput_device_config_tap_set_enabled(wlr_libinput_get_device_handle(dev) as _, 1);
                    }
                    wlr_cursor_attach_input_device(s.cursor, dev);
                }
                _ => {}
            }
            update_caps();
        });

        // wtype, ydotool-style tools and remote desktops.
        let vk = wlr_virtual_keyboard_manager_v1_create(s.display);
        s.ls.add(&mut (*vk).events.new_virtual_keyboard, |data| {
            let kb = data as *mut wlr_virtual_keyboard_v1;
            new_keyboard(&mut (*kb).keyboard.base, false);
            update_caps();
        });
        let vp = wlr_virtual_pointer_manager_v1_create(s.display);
        s.ls.add(&mut (*vp).events.new_virtual_pointer, |data| {
            let ev = data as *mut wlr_virtual_pointer_v1_new_pointer_event;
            wlr_cursor_attach_input_device(srv().cursor, &mut (*(*ev).new_pointer).pointer.base);
        });

        let c = s.cursor;
        s.ls.add(&mut (*c).events.motion, |data| {
            let _t = perf::span("input.motion");
            let s = srv();
            activity();
            let ev = data as *mut wlr_pointer_motion_event;
            wlr_cursor_move(s.cursor, &mut (*(*ev).pointer).base, (*ev).delta_x, (*ev).delta_y);
            wlr_relative_pointer_manager_v1_send_relative_motion(
                s.relative_pointer_mgr,
                s.seat,
                (*ev).time_msec as u64 * 1000,
                (*ev).delta_x,
                (*ev).delta_y,
                (*ev).unaccel_dx,
                (*ev).unaccel_dy,
            );
            motion((*ev).time_msec);
        });
        s.ls.add(&mut (*c).events.motion_absolute, |data| {
            let _t = perf::span("input.motion");
            let s = srv();
            activity();
            let ev = data as *mut wlr_pointer_motion_absolute_event;
            wlr_cursor_warp_absolute(s.cursor, &mut (*(*ev).pointer).base, (*ev).x, (*ev).y);
            motion((*ev).time_msec);
        });
        s.ls.add(&mut (*c).events.button, |data| {
            let _t = perf::span("input.button");
            activity();
            let ev = data as *mut wlr_pointer_button_event;
            if !button((*ev).time_msec, (*ev).button, (*ev).state) {
                wlr_seat_pointer_notify_button(srv().seat, (*ev).time_msec, (*ev).button, (*ev).state);
            }
        });
        s.ls.add(&mut (*c).events.axis, |data| {
            let s = srv();
            activity();
            let ev = data as *mut wlr_pointer_axis_event;
            wlr_seat_pointer_notify_axis(
                s.seat,
                (*ev).time_msec,
                (*ev).orientation,
                (*ev).delta,
                (*ev).delta_discrete,
                (*ev).source,
                (*ev).relative_direction,
            );
        });
        s.ls.add(&mut (*c).events.frame, |_| wlr_seat_pointer_notify_frame(srv().seat));

        let seat = s.seat;
        s.ls.add(&mut (*seat).events.request_set_cursor, |data| {
            let s = srv();
            let ev = data as *mut wlr_seat_pointer_request_set_cursor_event;
            if (*ev).seat_client == (*s.seat).pointer_state.focused_client {
                wlr_cursor_set_surface(s.cursor, (*ev).surface, (*ev).hotspot_x, (*ev).hotspot_y);
                s.cursor_name = "";
            }
        });
        let shape = wlr_cursor_shape_manager_v1_create(s.display, 1);
        s.ls.add(&mut (*shape).events.request_set_shape, |data| {
            let s = srv();
            let ev = data as *mut wlr_cursor_shape_manager_v1_request_set_shape_event;
            if (*ev).seat_client == (*s.seat).pointer_state.focused_client {
                let name = CStr::from_ptr(wlr_cursor_shape_v1_name((*ev).shape));
                s.cursor_theme.show(s.cursor, name);
                s.cursor_name = "";
            }
        });
        s.ls.add(&mut (*seat).events.request_set_selection, |data| {
            let ev = data as *mut wlr_seat_request_set_selection_event;
            wlr_seat_set_selection(srv().seat, (*ev).source, (*ev).serial);
        });
        s.ls.add(&mut (*seat).events.request_set_primary_selection, |data| {
            let ev = data as *mut wlr_seat_request_set_primary_selection_event;
            wlr_seat_set_primary_selection(srv().seat, (*ev).source, (*ev).serial);
        });
        s.ls.add(&mut (*seat).events.request_start_drag, |data| {
            let s = srv();
            let ev = data as *mut wlr_seat_request_start_drag_event;
            if wlr_seat_validate_pointer_grab_serial(s.seat, (*ev).origin, (*ev).serial) {
                wlr_seat_start_pointer_drag(s.seat, (*ev).drag, (*ev).serial);
            } else {
                wlr_data_source_destroy((*(*ev).drag).source);
            }
        });
        s.ls.add(&mut (*seat).events.start_drag, |data| {
            let s = srv();
            let drag = data as *mut wlr_drag;
            if (*drag).icon.is_null() {
                return;
            }
            s.drag_icon = wlr_scene_drag_icon_create(s.trees[T_DRAG], (*drag).icon);
            wlr_scene_node_set_position(&mut (*s.drag_icon).node, (*s.cursor).x as i32, (*s.cursor).y as i32);
            let ls = Box::into_raw(Box::new(Listeners::default()));
            (*ls).add(&mut (*drag).events.destroy, move |_: *mut c_void| {
                srv().drag_icon = null_mut();
                (*ls).unlink_all();
                crate::defer_drop(Box::from_raw(ls));
            });
        });
    }
    update_caps();
}
