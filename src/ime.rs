//! Input method relay. Clients that type through text-input-v3 (GTK 4, Qt,
//! Chromium, Gio, ...) reach the input method (fcitx5, ...) only through the
//! compositor: we pass the focused text field's state to the input method
//! over input-method-v2, its preedit and committed text back to the client,
//! hand it the keyboard while it grabs it, and place its candidate window at
//! the text cursor.

use crate::ffi::*;
use crate::listener::Listeners;
use crate::{T_IME, srv};
use std::ptr::null_mut;

struct Popup {
    p: *mut wlr_input_popup_surface_v2,
    tree: *mut wlr_scene_tree,
    ls: Listeners,
}

struct Relay {
    im: *mut wlr_input_method_v2,
    grab: *mut wlr_input_method_keyboard_grab_v2,
    inputs: Vec<*mut wlr_text_input_v3>,
    popups: Vec<*mut Popup>,
    /// Surface with keyboard focus.
    focus: *mut wlr_surface,
    im_ls: Listeners,
    grab_ls: Listeners,
}

static mut RELAY: Relay = Relay {
    im: null_mut(),
    grab: null_mut(),
    inputs: Vec::new(),
    popups: Vec::new(),
    focus: null_mut(),
    im_ls: Listeners::new(),
    grab_ls: Listeners::new(),
};

fn r() -> &'static mut Relay {
    // The compositor is single-threaded.
    #[allow(static_mut_refs)]
    unsafe {
        &mut RELAY
    }
}

unsafe fn client_of(resource: *mut wl_resource) -> *mut wl_client {
    if resource.is_null() {
        null_mut()
    } else {
        unsafe { wl_resource_get_client(resource) }
    }
}

/// The text input that is enabled in the focused surface.
fn active() -> *mut wlr_text_input_v3 {
    r().inputs
        .iter()
        .copied()
        .find(|&t| unsafe { (*t).current_enabled && !(*t).focused_surface.is_null() })
        .unwrap_or(null_mut())
}

/// Send a text input's state to the input method.
fn send_state(t: *mut wlr_text_input_v3) {
    let im = r().im;
    if im.is_null() {
        return;
    }
    unsafe {
        let c = &(*t).current;
        let f = (*t).active_features;
        if f & wlr_text_input_v3_features_WLR_TEXT_INPUT_V3_FEATURE_SURROUNDING_TEXT != 0
            && !c.surrounding.text.is_null()
        {
            wlr_input_method_v2_send_surrounding_text(
                im,
                c.surrounding.text,
                c.surrounding.cursor,
                c.surrounding.anchor,
            );
        }
        wlr_input_method_v2_send_text_change_cause(im, c.text_change_cause);
        if f & wlr_text_input_v3_features_WLR_TEXT_INPUT_V3_FEATURE_CONTENT_TYPE != 0 {
            wlr_input_method_v2_send_content_type(im, c.content_type.hint, c.content_type.purpose);
        }
        wlr_input_method_v2_send_done(im);
    }
    place_popups();
}

fn deactivate() {
    let im = r().im;
    if !im.is_null() {
        unsafe {
            wlr_input_method_v2_send_deactivate(im);
            wlr_input_method_v2_send_done(im);
        }
    }
    place_popups();
}

/// Keyboard focus moved to `surface` (null: nowhere).
pub fn focus_changed(surface: *mut wlr_surface) {
    let rl = r();
    if rl.focus == surface {
        return;
    }
    rl.focus = surface;
    let was_active = active();
    unsafe {
        for &t in &rl.inputs.clone() {
            let fs = (*t).focused_surface;
            if !fs.is_null() && fs != surface {
                if t == was_active {
                    deactivate();
                }
                leave(t);
            }
            enter(t, surface);
        }
    }
}

/// Tell `t` that `surface` has the focus, if it is its client's. Without an
/// input method nobody is told: there is nothing to type through.
unsafe fn enter(t: *mut wlr_text_input_v3, surface: *mut wlr_surface) {
    unsafe {
        if !r().im.is_null()
            && !surface.is_null()
            && (*t).focused_surface.is_null()
            && client_of((*t).resource) == client_of((*surface).resource)
        {
            wlr_text_input_v3_send_enter(t, surface);
        }
    }
}

unsafe fn leave(t: *mut wlr_text_input_v3) {
    unsafe {
        wlr_text_input_v3_send_leave(t);
        // Leaving ends what the client enabled. wlroots keeps it enabled and
        // would report the next enable as a plain commit.
        (*t).current_enabled = false;
    }
}

fn new_text_input(t: *mut wlr_text_input_v3) {
    let rl = r();
    rl.inputs.push(t);
    let ls = Box::into_raw(Box::new(Listeners::default()));
    unsafe {
        (*ls).add(&mut (*t).events.enable, move |_| {
            let im = r().im;
            if !im.is_null() && t == active() {
                wlr_input_method_v2_send_activate(im);
                send_state(t);
            }
        });
        (*ls).add(&mut (*t).events.commit, move |_| {
            if (*t).current_enabled && t == active() {
                send_state(t);
            }
        });
        // Another client's text input may be the active one by now.
        (*ls).add(&mut (*t).events.disable, move |_| {
            if !(*t).focused_surface.is_null() {
                deactivate();
            }
        });
        (*ls).add(&mut (*t).events.destroy, move |_| {
            let was_active = t == active();
            r().inputs.retain(|&x| x != t);
            if was_active {
                deactivate();
            }
            (*ls).unlink_all();
            crate::defer_drop(Box::from_raw(ls));
        });
        enter(t, rl.focus);
    }
}

/// The layout position of a surface's top-left corner, if we know where it is.
fn surface_origin(surface: *mut wlr_surface) -> Option<(i32, i32)> {
    unsafe {
        let tree = (*surface).data as *mut wlr_scene_tree;
        if tree.is_null() {
            return None;
        }
        let (mut x, mut y) = (0, 0);
        wlr_scene_node_coords(&mut (*tree).node, &mut x, &mut y);
        // xdg surface trees are placed at the window geometry, not the surface origin.
        let xs = wlr_xdg_surface_try_from_wlr_surface(surface);
        if !xs.is_null() {
            x -= (*xs).geometry.x;
            y -= (*xs).geometry.y;
        }
        Some((x, y))
    }
}

/// Put candidate windows under the text cursor, kept on the output.
fn place_popups() {
    let t = active();
    let s = srv();
    for &p in &r().popups {
        unsafe {
            let surf = (*(*p).p).surface;
            let origin = if t.is_null() {
                None
            } else {
                surface_origin((*t).focused_surface)
            };
            let Some((ox, oy)) = origin.filter(|_| (*surf).mapped) else {
                wlr_scene_node_set_enabled(&mut (*(*p).tree).node, false);
                continue;
            };
            let c = (*t).current.cursor_rectangle;
            let (cx, cy) = (ox + c.x, oy + c.y);
            let (w, h) = ((*surf).current.width, (*surf).current.height);
            let (mut x, mut y) = (cx, cy + c.height);
            let o = wlr_output_layout_output_at(s.output_layout, cx as f64, cy as f64);
            if !o.is_null() {
                let mut b = wlr_box::default();
                wlr_output_layout_get_box(s.output_layout, o, &mut b);
                if x + w > b.x + b.width {
                    x = (b.x + b.width - w).max(b.x);
                }
                if y + h > b.y + b.height {
                    y = (cy - h).max(b.y);
                }
            }
            wlr_scene_node_set_position(&mut (*(*p).tree).node, x, y);
            wlr_scene_node_set_enabled(&mut (*(*p).tree).node, true);
            let mut rect = wlr_box {
                x: cx - x,
                y: cy - y,
                width: c.width,
                height: c.height,
            };
            wlr_input_popup_surface_v2_send_text_input_rectangle((*p).p, &mut rect);
        }
    }
}

fn new_popup(pp: *mut wlr_input_popup_surface_v2) {
    let s = srv();
    unsafe {
        let tree = wlr_scene_tree_create(s.trees[T_IME]);
        wlr_scene_subsurface_tree_create(tree, (*pp).surface);
        wlr_scene_node_set_enabled(&mut (*tree).node, false);
        let p = Box::into_raw(Box::new(Popup {
            p: pp,
            tree,
            ls: Listeners::default(),
        }));
        r().popups.push(p);
        let surf = (*pp).surface;
        (*p).ls.add(&mut (*surf).events.map, |_| place_popups());
        (*p).ls.add(&mut (*surf).events.unmap, |_| place_popups());
        (*p).ls.add(&mut (*surf).events.commit, |_| place_popups());
        (*p).ls.add(&mut (*pp).events.destroy, move |_| {
            r().popups.retain(|&x| x != p);
            wlr_scene_node_destroy(&mut (*(*p).tree).node);
            (*p).ls.unlink_all();
            crate::defer_drop(Box::from_raw(p));
        });
    }
}

/// Whether `kb` is the input method's own virtual keyboard.
pub fn is_im_keyboard(kb: *mut wlr_keyboard) -> bool {
    let im = r().im;
    if im.is_null() {
        return false;
    }
    unsafe {
        let vk = wlr_input_device_get_virtual_keyboard(&mut (*kb).base);
        !vk.is_null() && client_of((*vk).resource) == client_of((*im).resource)
    }
}

/// The input method's keyboard grab, while a text input has the focus and
/// unless `kb` is the input method's own virtual keyboard (keys it sends
/// back must reach the client).
pub fn keyboard_grab(kb: *mut wlr_keyboard) -> *mut wlr_input_method_keyboard_grab_v2 {
    let rl = r();
    let focused = rl.inputs.iter().any(|&t| unsafe { !(*t).focused_surface.is_null() });
    if rl.grab.is_null() || !focused || is_im_keyboard(kb) {
        return null_mut();
    }
    rl.grab
}

fn new_input_method(im: *mut wlr_input_method_v2) {
    let rl = r();
    unsafe {
        if !rl.im.is_null() {
            wlr_input_method_v2_send_unavailable(im);
            return;
        }
        rl.im = im;
        rl.im_ls = Listeners::default();
        rl.im_ls.add(&mut (*im).events.commit, move |_| {
            let t = active();
            if t.is_null() {
                return;
            }
            let c = &(*im).current;
            if !c.preedit.text.is_null() {
                wlr_text_input_v3_send_preedit_string(t, c.preedit.text, c.preedit.cursor_begin, c.preedit.cursor_end);
            }
            if !c.commit_text.is_null() {
                wlr_text_input_v3_send_commit_string(t, c.commit_text);
            }
            if c.delete.before_length > 0 || c.delete.after_length > 0 {
                wlr_text_input_v3_send_delete_surrounding_text(t, c.delete.before_length, c.delete.after_length);
            }
            wlr_text_input_v3_send_done(t);
        });
        rl.im_ls.add(&mut (*im).events.new_popup_surface, |data| {
            new_popup(data as *mut wlr_input_popup_surface_v2)
        });
        rl.im_ls.add(&mut (*im).events.grab_keyboard, |data| {
            let rl = r();
            let grab = data as *mut wlr_input_method_keyboard_grab_v2;
            rl.grab = grab;
            let kb = wlr_seat_get_keyboard(srv().seat);
            if !kb.is_null() && !keyboard_grab(kb).is_null() {
                wlr_input_method_keyboard_grab_v2_set_keyboard(grab, kb);
            }
            rl.grab_ls = Listeners::default();
            rl.grab_ls.add(&mut (*grab).events.destroy, |_| {
                let rl = r();
                rl.grab = null_mut();
                rl.grab_ls.unlink_all();
                // Clients may have missed modifier changes while the input method had the keyboard.
                let s = srv();
                let kb = wlr_seat_get_keyboard(s.seat);
                if !kb.is_null() {
                    wlr_seat_keyboard_notify_modifiers(s.seat, &mut (*kb).modifiers);
                }
            });
        });
        rl.im_ls.add(&mut (*im).events.destroy, |_| {
            let rl = r();
            rl.im = null_mut();
            rl.grab = null_mut();
            rl.grab_ls.unlink_all();
            rl.im_ls.unlink_all();
            // Clients drop their preedit, and enable again once an input method is back.
            for &t in &rl.inputs.clone() {
                if !(*t).focused_surface.is_null() {
                    leave(t);
                }
            }
            place_popups();
        });
        let focus = rl.focus;
        for &t in &rl.inputs.clone() {
            enter(t, focus);
        }
        let t = active();
        if !t.is_null() {
            wlr_input_method_v2_send_activate(im);
            send_state(t);
        }
    }
}

pub fn init() {
    let s = srv();
    unsafe {
        let ti = wlr_text_input_manager_v3_create(s.display);
        s.ls.add(&mut (*ti).events.new_text_input, |data| {
            new_text_input(data as *mut wlr_text_input_v3)
        });
        let im = wlr_input_method_manager_v2_create(s.display);
        s.ls.add(&mut (*im).events.new_input_method, |data| {
            new_input_method(data as *mut wlr_input_method_v2)
        });
    }
}
