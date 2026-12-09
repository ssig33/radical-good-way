//! Windows. Every normal window fills the usable area of its output (or half
//! of it, or the whole output when fullscreen). Dialogs and fixed-size windows
//! float centered at their own size. Nothing moves except on request, and
//! nothing animates.

use crate::ffi::*;
use crate::listener::Listeners;
use crate::{T_FULLSCREEN, T_UNMANAGED, T_WINDOWS, Tag, cstr, input, layer, output, perf, srv};
use std::ffi::{CString, c_void};
use std::ptr::null_mut;

const BORDER: i32 = 2;
const INACTIVE: [f32; 4] = [0.30, 0.30, 0.30, 1.0];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Max,
    Left,
    Right,
    Float,
    Full,
}

pub enum Shell {
    Xdg(*mut wlr_xdg_toplevel),
    X11(*mut wlr_xwayland_surface),
}

#[repr(C)]
pub struct View {
    tag: Tag,
    pub shell: Shell,
    /// Container: positioned at the top-left of the window content.
    tree: *mut wlr_scene_tree,
    border: [*mut wlr_scene_rect; 4],
    pub mode: Mode,
    /// Mode to return to when leaving fullscreen.
    restore: Mode,
    pub output: *mut output::Output,
    mapped: bool,
    /// Override-redirect X11 window (menus, tooltips): not managed at all.
    unmanaged: bool,
    foreign: *mut wlr_foreign_toplevel_handle_v1,
    foreign_output: *mut wlr_output,
    deco: *mut wlr_xdg_toplevel_decoration_v1,
    ls: Listeners,
    surface_ls: Listeners,
    foreign_ls: Listeners,
    deco_ls: Listeners,
}

impl View {
    fn new(shell: Shell) -> *mut View {
        Box::into_raw(Box::new(View {
            tag: Tag::View,
            shell,
            tree: null_mut(),
            border: [null_mut(); 4],
            mode: Mode::Max,
            restore: Mode::Max,
            output: null_mut(),
            mapped: false,
            unmanaged: false,
            foreign: null_mut(),
            foreign_output: null_mut(),
            deco: null_mut(),
            ls: Listeners::default(),
            surface_ls: Listeners::default(),
            foreign_ls: Listeners::default(),
            deco_ls: Listeners::default(),
        }))
    }
}

pub fn surface(v: *mut View) -> *mut wlr_surface {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => (*(*t).base).surface,
            Shell::X11(x) => (*x).surface,
        }
    }
}

fn title(v: *mut View) -> (String, String) {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => (cstr((*t).title), cstr((*t).app_id)),
            Shell::X11(x) => (cstr((*x).title), cstr((*x).class)),
        }
    }
}

/// Size the client would like when floating.
fn natural_size(v: *mut View) -> (i32, i32) {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => {
                let g = (*(*t).base).geometry;
                (g.width, g.height)
            }
            Shell::X11(x) => ((*x).width as i32, (*x).height as i32),
        }
    }
}

fn create_tree(v: *mut View, content: impl FnOnce(*mut wlr_scene_tree)) {
    let s = srv();
    unsafe {
        let parent = s.trees[if (*v).unmanaged { T_UNMANAGED } else { T_WINDOWS }];
        let tree = wlr_scene_tree_create(parent);
        (*tree).node.data = v as *mut c_void;
        if !(*v).unmanaged {
            for b in (*v).border.iter_mut() {
                *b = wlr_scene_rect_create(tree, 0, 0, INACTIVE.as_ptr());
            }
        }
        content(tree);
        (*v).tree = tree;
    }
}

/// Put the window where its mode says and tell the client its size.
pub fn place(v: *mut View) {
    let _t = perf::span("view.place");
    unsafe {
        if !(*v).mapped || (*v).unmanaged || (*v).output.is_null() {
            return;
        }
        let o = &*(*v).output;
        let u = o.usable;
        let b = if (*v).mode == Mode::Full { 0 } else { BORDER };
        let area = match (*v).mode {
            Mode::Full => o.full,
            Mode::Max => u,
            Mode::Left => wlr_box {
                width: u.width / 2,
                ..u
            },
            Mode::Right => wlr_box {
                x: u.x + u.width / 2,
                width: u.width - u.width / 2,
                ..u
            },
            Mode::Float => {
                let (w, h) = natural_size(v);
                let (w, h) = ((w + 2 * b).min(u.width), (h + 2 * b).min(u.height));
                wlr_box {
                    x: u.x + (u.width - w) / 2,
                    y: u.y + (u.height - h) / 2,
                    width: w,
                    height: h,
                }
            }
        };
        let inner = wlr_box {
            x: area.x + b,
            y: area.y + b,
            width: (area.width - 2 * b).max(1),
            height: (area.height - 2 * b).max(1),
        };

        let s = srv();
        let parent = s.trees[if (*v).mode == Mode::Full {
            T_FULLSCREEN
        } else {
            T_WINDOWS
        }];
        if (*(*v).tree).node.parent != parent {
            wlr_scene_node_reparent(&mut (*(*v).tree).node, parent);
        }
        wlr_scene_node_set_position(&mut (*(*v).tree).node, inner.x, inner.y);
        let (w, h) = (inner.width, inner.height);
        let rects = [
            (-b, -b, w + 2 * b, b),
            (-b, h, w + 2 * b, b),
            (-b, 0, b, h),
            (w, 0, b, h),
        ];
        for (r, (x, y, rw, rh)) in (*v).border.iter().zip(rects) {
            wlr_scene_node_set_enabled(&mut (**r).node, b > 0);
            wlr_scene_node_set_position(&mut (**r).node, x, y);
            wlr_scene_rect_set_size(*r, rw, rh);
        }

        match (*v).shell {
            Shell::Xdg(t) => {
                if (*v).mode != Mode::Float {
                    wlr_xdg_toplevel_set_size(t, w, h);
                }
                let edges = match (*v).mode {
                    Mode::Max | Mode::Full => 15,
                    Mode::Left => wlr_edges_WLR_EDGE_TOP | wlr_edges_WLR_EDGE_BOTTOM | wlr_edges_WLR_EDGE_LEFT,
                    Mode::Right => wlr_edges_WLR_EDGE_TOP | wlr_edges_WLR_EDGE_BOTTOM | wlr_edges_WLR_EDGE_RIGHT,
                    Mode::Float => 0,
                };
                wlr_xdg_toplevel_set_tiled(t, edges);
                wlr_xdg_toplevel_set_maximized(t, (*v).mode == Mode::Max);
                wlr_xdg_toplevel_set_fullscreen(t, (*v).mode == Mode::Full);
            }
            Shell::X11(x) => {
                wlr_xwayland_surface_configure(x, inner.x as i16, inner.y as i16, w as u16, h as u16);
                wlr_xwayland_surface_set_fullscreen(x, (*v).mode == Mode::Full);
            }
        }

        if !(*v).foreign.is_null() && (*v).foreign_output != o.wlr {
            if !(*v).foreign_output.is_null() {
                wlr_foreign_toplevel_handle_v1_output_leave((*v).foreign, (*v).foreign_output);
            }
            wlr_foreign_toplevel_handle_v1_output_enter((*v).foreign, o.wlr);
            (*v).foreign_output = o.wlr;
        }
    }
}

pub fn set_mode(v: *mut View, mode: Mode) {
    unsafe {
        if mode == Mode::Full && (*v).mode != Mode::Full {
            (*v).restore = (*v).mode;
        }
        (*v).mode = mode;
        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_set_fullscreen((*v).foreign, mode == Mode::Full);
        }
    }
    place(v);
}

pub fn toggle_fullscreen(v: *mut View) {
    let m = unsafe {
        if (*v).mode == Mode::Full {
            (*v).restore
        } else {
            Mode::Full
        }
    };
    set_mode(v, m);
}

pub fn close(v: *mut View) {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => wlr_xdg_toplevel_send_close(t),
            Shell::X11(x) => wlr_xwayland_surface_close(x),
        }
    }
}

fn set_active(v: *mut View, on: bool) {
    let s = srv();
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => {
                wlr_xdg_toplevel_set_activated(t, on);
            }
            Shell::X11(x) => {
                wlr_xwayland_surface_activate(x, on);
                if on {
                    wlr_xwayland_surface_restack(x, null_mut(), 0);
                }
            }
        }
        let color = if on { s.cfg.active_color } else { INACTIVE };
        for r in (*v).border {
            if !r.is_null() {
                wlr_scene_rect_set_color(r, color.as_ptr());
            }
        }
        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_set_activated((*v).foreign, on);
        }
    }
}

/// Raise `v`, make it the active window and give it the keyboard.
pub fn focus(v: *mut View) {
    let _t = perf::span("view.focus");
    let s = srv();
    unsafe {
        if !(*v).mapped {
            return;
        }
        if s.focused != v {
            if !s.focused.is_null() {
                set_active(s.focused, false);
            }
            s.focused = v;
            set_active(v, true);
        }
        s.views.retain(|&x| x != v);
        s.views.insert(0, v);
        wlr_scene_node_raise_to_top(&mut (*(*v).tree).node);
        if layer::exclusive_focus() {
            return;
        }
        s.focused_layer = null_mut();
        input::keyboard_enter(surface(v));
    }
}

/// Alt+Tab: bring the least recently used window to the front.
pub fn cycle() {
    if let Some(&v) = srv().views.last() {
        focus(v);
    }
}

fn map(v: *mut View) {
    let _t = perf::span("view.map");
    let s = srv();
    unsafe {
        (*v).mapped = true;
        // Some toolkits announce a fixed size only with their first buffer.
        if let Shell::Xdg(t) = (*v).shell
            && (*v).mode != Mode::Full
            && wants_float(t)
        {
            (*v).mode = Mode::Float;
        }
        if (*v).output.is_null() {
            (*v).output = output::at_cursor();
        }
        if (*v).unmanaged {
            if let Shell::X11(x) = (*v).shell {
                wlr_scene_node_set_position(&mut (*(*v).tree).node, (*x).x as i32, (*x).y as i32);
                if wlr_xwayland_surface_override_redirect_wants_focus(x) {
                    input::keyboard_enter((*x).surface);
                }
            }
            return;
        }
        wlr_scene_node_set_enabled(&mut (*(*v).tree).node, true);
        s.views.insert(0, v);

        let f = wlr_foreign_toplevel_handle_v1_create(s.foreign_mgr);
        (*v).foreign = f;
        (*v).foreign_output = null_mut();
        update_title(v);
        wlr_foreign_toplevel_handle_v1_set_fullscreen(f, (*v).mode == Mode::Full);
        (*v).foreign_ls
            .add(&mut (*f).events.request_activate, move |_| focus(v));
        (*v).foreign_ls.add(&mut (*f).events.request_close, move |_| close(v));
        (*v).foreign_ls.add(&mut (*f).events.request_fullscreen, move |data| {
            let ev = data as *mut wlr_foreign_toplevel_handle_v1_fullscreen_event;
            let restore = (*v).restore;
            set_mode(
                v,
                if (*ev).fullscreen {
                    Mode::Full
                } else if (*v).mode == Mode::Full {
                    restore
                } else {
                    (*v).mode
                },
            );
        });

        place(v);
        focus(v);
    }
    input::refresh_pointer();
}

fn unmap(v: *mut View) {
    let s = srv();
    unsafe {
        (*v).mapped = false;
        if (*v).unmanaged {
            return;
        }
        wlr_scene_node_set_enabled(&mut (*(*v).tree).node, false);
        s.views.retain(|&x| x != v);
        (*v).foreign_ls.unlink_all();
        (*v).foreign_ls = Listeners::default();
        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_destroy((*v).foreign);
            (*v).foreign = null_mut();
        }
        if s.focused == v {
            s.focused = null_mut();
            match s.views.first() {
                Some(&next) => focus(next),
                None => {
                    if s.focused_layer.is_null() {
                        wlr_seat_keyboard_notify_clear_focus(s.seat);
                    }
                }
            }
        }
    }
    input::refresh_pointer();
}

fn update_title(v: *mut View) {
    unsafe {
        if (*v).foreign.is_null() {
            return;
        }
        let (t, a) = title(v);
        let t = CString::new(t).unwrap_or_default();
        let a = CString::new(a).unwrap_or_default();
        wlr_foreign_toplevel_handle_v1_set_title((*v).foreign, t.as_ptr());
        wlr_foreign_toplevel_handle_v1_set_app_id((*v).foreign, a.as_ptr());
    }
}

fn destroy(v: *mut View) {
    unsafe {
        (*v).ls.unlink_all();
        (*v).surface_ls.unlink_all();
        (*v).foreign_ls.unlink_all();
        (*v).deco_ls.unlink_all();
        if !(*v).tree.is_null() {
            wlr_scene_node_destroy(&mut (*(*v).tree).node);
        }
        crate::defer_drop(Box::from_raw(v));
    }
}

// ---------------------------------------------------------------- xdg-shell

fn wants_float(t: *mut wlr_xdg_toplevel) -> bool {
    unsafe {
        let c = &(*t).current;
        !(*t).parent.is_null()
            || (c.min_width > 0 && c.min_width == c.max_width && c.min_height > 0 && c.min_height == c.max_height)
    }
}

fn set_server_side(d: *mut wlr_xdg_toplevel_decoration_v1) {
    unsafe {
        if (*(*(*d).toplevel).base).initialized {
            wlr_xdg_toplevel_decoration_v1_set_mode(
                d,
                wlr_xdg_toplevel_decoration_v1_mode_WLR_XDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE,
            );
        }
    }
}

fn new_toplevel(t: *mut wlr_xdg_toplevel) {
    unsafe {
        let v = View::new(Shell::Xdg(t));
        let base = (*t).base;
        (*base).data = v as *mut c_void;
        create_tree(v, |tree| {
            let content = wlr_scene_xdg_surface_create(tree, base);
            (*(*base).surface).data = content as *mut c_void;
        });
        wlr_scene_node_set_enabled(&mut (*(*v).tree).node, false);

        let surf = (*base).surface;
        (*v).ls.add(&mut (*surf).events.commit, move |_| {
            let _t = perf::span("xdg.commit");
            if (*base).initial_commit {
                (*v).output = output::at_cursor();
                (*v).mode = if (*t).requested.fullscreen {
                    Mode::Full
                } else if wants_float(t) {
                    Mode::Float
                } else {
                    Mode::Max
                };
                wlr_xdg_toplevel_set_wm_capabilities(
                    t,
                    wlr_xdg_toplevel_wm_capabilities_WLR_XDG_TOPLEVEL_WM_CAPABILITIES_FULLSCREEN,
                );
                if !(*v).deco.is_null() {
                    set_server_side((*v).deco);
                }
                if (*v).mode == Mode::Float || (*v).output.is_null() {
                    wlr_xdg_surface_schedule_configure(base);
                } else {
                    // Configure the final size before the first frame, so it is drawn once.
                    (*v).mapped = true;
                    place(v);
                    (*v).mapped = false;
                }
            } else if (*v).mapped && (*v).mode == Mode::Float {
                // The right and bottom borders sit at the content's width and height.
                let g = (*base).geometry;
                if (*(*v).border[3]).node.x != g.width || (*(*v).border[1]).node.y != g.height {
                    place(v);
                }
            }
        });
        (*v).ls.add(&mut (*surf).events.map, move |_| map(v));
        (*v).ls.add(&mut (*surf).events.unmap, move |_| unmap(v));
        (*v).ls.add(&mut (*t).events.destroy, move |_| destroy(v));
        (*v).ls.add(&mut (*t).events.request_fullscreen, move |_| {
            if (*v).mapped {
                let want = (*t).requested.fullscreen;
                if want != ((*v).mode == Mode::Full) {
                    toggle_fullscreen(v);
                    return;
                }
            }
            if (*base).initialized {
                wlr_xdg_surface_schedule_configure(base);
            }
        });
        (*v).ls.add(&mut (*t).events.request_maximize, move |_| {
            if (*base).initialized {
                wlr_xdg_surface_schedule_configure(base);
            }
        });
        (*v).ls.add(&mut (*t).events.set_title, move |_| update_title(v));
        (*v).ls.add(&mut (*t).events.set_app_id, move |_| update_title(v));
    }
}

/// Popups go into the scene under `parent_tree` and are kept on their output.
pub fn new_popup(popup: *mut wlr_xdg_popup, parent_tree: *mut wlr_scene_tree) {
    unsafe {
        let base = (*popup).base;
        let tree = wlr_scene_xdg_surface_create(parent_tree, base);
        (*(*base).surface).data = tree as *mut c_void;
        let ls = Box::into_raw(Box::new(Listeners::default()));
        let unconstrain = move || {
            // Find the window or layer surface the popup chain belongs to.
            let mut node = &mut (*parent_tree).node as *mut wlr_scene_node;
            while !node.is_null() && (*node).data.is_null() {
                node = if (*node).parent.is_null() {
                    null_mut()
                } else {
                    &mut (*(*node).parent).node
                };
            }
            if node.is_null() {
                return;
            }
            let (mut x, mut y) = (0, 0);
            wlr_scene_node_coords(node, &mut x, &mut y);
            let o = output::at_cursor();
            if o.is_null() {
                return;
            }
            let f = (*o).full;
            let b = wlr_box {
                x: f.x - x,
                y: f.y - y,
                width: f.width,
                height: f.height,
            };
            wlr_xdg_popup_unconstrain_from_box(popup, &b);
        };
        (*ls).add(&mut (*(*base).surface).events.commit, move |_| {
            if (*base).initial_commit {
                unconstrain();
                wlr_xdg_surface_schedule_configure(base);
            }
        });
        (*ls).add(&mut (*popup).events.reposition, move |_| unconstrain());
        (*ls).add(&mut (*popup).events.destroy, move |_| {
            (*ls).unlink_all();
            crate::defer_drop(Box::from_raw(ls));
        });
    }
}

// ---------------------------------------------------------------- Xwayland

fn x11_wants_float(x: *mut wlr_xwayland_surface) -> bool {
    unsafe {
        if !(*x).parent.is_null() || (*x).modal {
            return true;
        }
        let h = (*x).size_hints;
        !h.is_null()
            && (*h).min_width > 0
            && (*h).min_width == (*h).max_width
            && (*h).min_height > 0
            && (*h).min_height == (*h).max_height
    }
}

fn new_x11_surface(x: *mut wlr_xwayland_surface) {
    unsafe {
        let v = View::new(Shell::X11(x));
        (*v).ls.add(&mut (*x).events.associate, move |_| {
            let surf = (*x).surface;
            (*v).surface_ls.add(&mut (*surf).events.map, move |_| {
                (*v).unmanaged = (*x).override_redirect;
                create_tree(v, |tree| {
                    wlr_scene_subsurface_tree_create(tree, (*x).surface);
                });
                (*v).mode = if (*x).fullscreen {
                    Mode::Full
                } else if x11_wants_float(x) {
                    Mode::Float
                } else {
                    Mode::Max
                };
                map(v);
            });
            (*v).surface_ls.add(&mut (*surf).events.unmap, move |_| {
                unmap(v);
                if !(*v).tree.is_null() {
                    wlr_scene_node_destroy(&mut (*(*v).tree).node);
                    (*v).tree = null_mut();
                }
            });
        });
        (*v).ls.add(&mut (*x).events.dissociate, move |_| {
            (*v).surface_ls.unlink_all();
            (*v).surface_ls = Listeners::default();
        });
        (*v).ls.add(&mut (*x).events.destroy, move |_| destroy(v));
        (*v).ls.add(&mut (*x).events.request_configure, move |data| {
            let ev = data as *mut wlr_xwayland_surface_configure_event;
            if !(*v).mapped || (*v).unmanaged {
                wlr_xwayland_surface_configure(x, (*ev).x, (*ev).y, (*ev).width, (*ev).height);
            } else {
                place(v);
            }
        });
        (*v).ls.add(&mut (*x).events.set_geometry, move |_| {
            if (*v).mapped && (*v).unmanaged {
                wlr_scene_node_set_position(&mut (*(*v).tree).node, (*x).x as i32, (*x).y as i32);
            }
        });
        (*v).ls.add(&mut (*x).events.request_activate, move |_| {
            if (*v).mapped && !(*v).unmanaged {
                focus(v);
            }
        });
        (*v).ls.add(&mut (*x).events.request_fullscreen, move |_| {
            if (*v).mapped && !(*v).unmanaged && (*x).fullscreen != ((*v).mode == Mode::Full) {
                toggle_fullscreen(v);
            }
        });
        (*v).ls.add(&mut (*x).events.set_title, move |_| update_title(v));
        (*v).ls.add(&mut (*x).events.set_class, move |_| update_title(v));
    }
}

pub fn init_xwayland() {
    let s = srv();
    unsafe {
        let xw = wlr_xwayland_create(s.display, s.compositor, true);
        if xw.is_null() {
            return;
        }
        std::env::set_var("DISPLAY", cstr((*xw).display_name));
        s.ls.add(&mut (*xw).events.ready, move |_| wlr_xwayland_set_seat(xw, srv().seat));
        s.ls.add(&mut (*xw).events.new_surface, |data| {
            new_x11_surface(data as *mut wlr_xwayland_surface)
        });
    }
}

pub fn init() {
    let s = srv();
    unsafe {
        let xdg = wlr_xdg_shell_create(s.display, 6);
        s.ls.add(&mut (*xdg).events.new_toplevel, |data| {
            new_toplevel(data as *mut wlr_xdg_toplevel)
        });
        s.ls.add(&mut (*xdg).events.new_popup, |data| {
            let popup = data as *mut wlr_xdg_popup;
            let parent = (*popup).parent;
            // Layer-shell popups get their parent later, through the layer surface.
            if !parent.is_null() && !(*parent).data.is_null() {
                new_popup(popup, (*parent).data as *mut wlr_scene_tree);
            }
        });

        let deco = wlr_xdg_decoration_manager_v1_create(s.display);
        s.ls.add(&mut (*deco).events.new_toplevel_decoration, |data| {
            let d = data as *mut wlr_xdg_toplevel_decoration_v1;
            let v = (*(*(*d).toplevel).base).data as *mut View;
            if v.is_null() {
                return;
            }
            (*v).deco = d;
            (*v).deco_ls
                .add(&mut (*d).events.request_mode, move |_| set_server_side(d));
            (*v).deco_ls.add(&mut (*d).events.destroy, move |_| {
                (*v).deco = null_mut();
                (*v).deco_ls.unlink_all();
            });
            set_server_side(d);
        });

        let activation = wlr_xdg_activation_v1_create(s.display);
        s.ls.add(&mut (*activation).events.request_activate, |data| {
            let ev = data as *mut wlr_xdg_activation_v1_request_activate_event;
            let t = wlr_xdg_toplevel_try_from_wlr_surface((*ev).surface);
            if !t.is_null() && !(*(*t).base).data.is_null() {
                focus((*(*t).base).data as *mut View);
            }
        });
    }
}
