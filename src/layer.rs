//! wlr-layer-shell: waybar, fuzzel, wallpapers, notifications.

use crate::ffi::*;
use crate::listener::Listeners;
use crate::{T_BACKGROUND, T_BOTTOM, T_OVERLAY, T_TOP, Tag, input, output, perf, srv, view};
use std::ptr::null_mut;

#[repr(C)]
pub struct LayerSurface {
    tag: Tag,
    pub wlr: *mut wlr_layer_surface_v1,
    pub scene: *mut wlr_scene_layer_surface_v1,
    pub output: *mut output::Output,
    layer: u32,
    ls: Listeners,
}

fn tree_for(layer: u32) -> *mut wlr_scene_tree {
    let t = &srv().trees;
    match layer {
        0 => t[T_BACKGROUND],
        1 => t[T_BOTTOM],
        2 => t[T_TOP],
        _ => t[T_OVERLAY],
    }
}

/// Give keyboard focus to a layer surface (launchers, lock screens).
pub fn focus(l: *mut LayerSurface) {
    let s = srv();
    s.focused_layer = l;
    unsafe { input::keyboard_enter((*(*l).wlr).surface) };
}

/// Drop layer focus and give the keyboard back to the focused window.
pub fn unfocus(l: *mut LayerSurface) {
    let s = srv();
    if s.focused_layer != l {
        return;
    }
    s.focused_layer = null_mut();
    match s.views.first() {
        Some(&v) => view::focus(v),
        None => unsafe { wlr_seat_keyboard_notify_clear_focus(s.seat) },
    }
}

pub fn exclusive_focus() -> bool {
    let l = srv().focused_layer;
    !l.is_null()
        && unsafe { (*(*l).wlr).current.keyboard_interactive }
            == zwlr_layer_surface_v1_keyboard_interactivity_ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE
}

fn new_surface(w: *mut wlr_layer_surface_v1) {
    unsafe {
        if (*w).output.is_null() {
            let o = output::at_cursor();
            if o.is_null() {
                wlr_layer_surface_v1_destroy(w);
                return;
            }
            (*w).output = (*o).wlr;
        }
        let o = output::find((*w).output);
        let layer = (*w).pending.layer;
        let scene = wlr_scene_layer_surface_v1_create(tree_for(layer), w);
        let l = Box::into_raw(Box::new(LayerSurface {
            tag: Tag::Layer,
            wlr: w,
            scene,
            output: o,
            layer,
            ls: Listeners::default(),
        }));
        (*(*scene).tree).node.data = l as *mut _;
        (*(*w).surface).data = (*scene).tree as *mut _;
        (*o).layers.push(l);

        let surface = (*w).surface;
        (*l).ls.add(&mut (*surface).events.commit, move |_| {
            let _t = perf::span("layer.commit");
            let w = (*l).wlr;
            if !(*w).initialized {
                return;
            }
            if (*w).current.layer != (*l).layer {
                (*l).layer = (*w).current.layer;
                wlr_scene_node_reparent(&mut (*(*(*l).scene).tree).node, tree_for((*l).layer));
            }
            if (*w).initial_commit || (*w).current.committed != 0 {
                output::arrange((*l).output);
            }
        });
        (*l).ls.add(&mut (*surface).events.map, move |_| {
            let w = (*l).wlr;
            output::arrange((*l).output);
            let ki = (*w).current.keyboard_interactive;
            if ki != zwlr_layer_surface_v1_keyboard_interactivity_ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_NONE
                && (*w).current.layer >= 2
            {
                focus(l);
            }
        });
        (*l).ls.add(&mut (*surface).events.unmap, move |_| {
            unfocus(l);
            output::arrange((*l).output);
        });
        (*l).ls.add(&mut (*w).events.new_popup, move |data| {
            view::new_popup(data as *mut wlr_xdg_popup, (*(*l).scene).tree);
        });
        (*l).ls.add(&mut (*w).events.destroy, move |_| {
            unfocus(l);
            (*l).ls.unlink_all();
            let o = (*l).output;
            if !o.is_null() {
                (*o).layers.retain(|&x| x != l);
                output::arrange(o);
            }
            crate::defer_drop(Box::from_raw(l));
        });
    }
}

pub fn init() {
    let s = srv();
    unsafe {
        let shell = wlr_layer_shell_v1_create(s.display, 4);
        s.ls.add(&mut (*shell).events.new_surface, |data| {
            new_surface(data as *mut wlr_layer_surface_v1)
        });
    }
}
