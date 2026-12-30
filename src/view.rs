//! Windows, stacked like on any ordinary desktop: each window has a title bar
//! with minimize / maximize / close buttons and a thin border, can be moved
//! by its title bar and resized by its edges, and the clicked window comes to
//! the front. Windows that draw their own decorations get none from us.
//! Nothing animates.

use crate::deco::{self, BORDER, Button, TITLE_H, TitleBar, TitleState};
use crate::ffi::*;
use crate::listener::Listeners;
use crate::{T_UNMANAGED, Tag, cstr, input, layer, menu, output, perf, srv, switcher, workspace};
use std::ffi::{CString, c_void};
use std::ptr::null_mut;
use std::rc::Rc;

/// Invisible margin outside a window's frame where its edges can be grabbed.
const RESIZE_MARGIN: i32 = 6;
/// Corner grab zones extend this far along the edges.
const CORNER: i32 = 16;
const MIN_W: i32 = 120;
const MIN_H: i32 = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Max,
    Left,
    Right,
    Full,
}

pub enum Shell {
    Xdg(*mut wlr_xdg_toplevel),
    X11(*mut wlr_xwayland_surface),
}

/// Part of a window frame under the pointer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Region {
    None,
    Title,
    Button(Button),
    /// `wlr_edges` bits.
    Edge(u32),
}

#[repr(C)]
pub struct View {
    tag: Tag,
    pub shell: Shell,
    /// Container, positioned at the top-left corner of the window content.
    tree: *mut wlr_scene_tree,
    border: [*mut wlr_scene_rect; 4],
    title: Option<TitleBar>,
    pub mode: Mode,
    /// Mode to return to when leaving fullscreen.
    restore: Mode,
    /// Content box while in `Mode::Normal`.
    geom: wlr_box,
    /// Content box as last laid out.
    shown: wlr_box,
    /// Edges being dragged during an interactive resize.
    resize_edges: u32,
    /// The last configure of a resize that ended. Until the client has answered
    /// it, `geom` and `resize_edges` stay as they were.
    settling: Option<u32>,
    minimized: bool,
    /// Mapped while there was no output: `geom` is chosen once there is one.
    unplaced: bool,
    hover: Option<Button>,
    pub output: *mut output::Output,
    /// Index into `Server::workspaces`.
    pub ws: usize,
    mapped: bool,
    /// Override-redirect X11 window (menus, tooltips): not managed at all.
    unmanaged: bool,
    foreign: *mut wlr_foreign_toplevel_handle_v1,
    foreign_output: *mut wlr_output,
    xdg_deco: *mut wlr_xdg_toplevel_decoration_v1,
    xdg_ssd: bool,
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
            title: None,
            mode: Mode::Normal,
            restore: Mode::Normal,
            geom: wlr_box::default(),
            shown: wlr_box::default(),
            resize_edges: 0,
            settling: None,
            minimized: false,
            unplaced: false,
            hover: None,
            output: null_mut(),
            ws: 0,
            mapped: false,
            unmanaged: false,
            foreign: null_mut(),
            foreign_output: null_mut(),
            xdg_deco: null_mut(),
            xdg_ssd: false,
            ls: Listeners::default(),
            surface_ls: Listeners::default(),
            foreign_ls: Listeners::default(),
            deco_ls: Listeners::default(),
        }))
    }
}

/// Surfaces that asked for server-side decorations through the older KDE protocol (GTK 3).
static mut KDE_SSD: Vec<*mut wlr_surface> = Vec::new();

pub fn surface(v: *mut View) -> *mut wlr_surface {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => (*(*t).base).surface,
            Shell::X11(x) => (*x).surface,
        }
    }
}

fn title(v: *mut View) -> String {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => cstr((*t).title),
            Shell::X11(x) => cstr((*x).title),
        }
    }
}

fn app_id(v: *mut View) -> String {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => cstr((*t).app_id),
            Shell::X11(x) => cstr((*x).class),
        }
    }
}

/// Whether we draw the frame.
fn ssd(v: *mut View) -> bool {
    unsafe {
        match (*v).shell {
            #[allow(static_mut_refs)]
            Shell::Xdg(t) => (*v).xdg_ssd || KDE_SSD.contains(&(*(*t).base).surface),
            Shell::X11(x) => (*x).decorations == 0,
        }
    }
}

/// Border and title bar thickness for the current mode.
fn extents(v: *mut View) -> (i32, i32) {
    unsafe {
        if !ssd(v) || (*v).mode == Mode::Full {
            (0, 0)
        } else if (*v).mode == Mode::Max {
            (0, TITLE_H)
        } else {
            (BORDER, TITLE_H)
        }
    }
}

/// The size the client last committed.
fn committed_size(v: *mut View) -> (i32, i32) {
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

fn min_size(v: *mut View) -> (i32, i32) {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => ((*t).current.min_width.max(MIN_W), (*t).current.min_height.max(MIN_H)),
            Shell::X11(x) => {
                let h = (*x).size_hints;
                if h.is_null() {
                    (MIN_W, MIN_H)
                } else {
                    ((*h).min_width.max(MIN_W), (*h).min_height.max(MIN_H))
                }
            }
        }
    }
}

/// Ask the client for a content size (Normal mode).
fn request_size(v: *mut View, w: i32, h: i32) {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => {
                wlr_xdg_toplevel_set_size(t, w, h);
            }
            Shell::X11(x) => {
                let g = (*v).geom;
                wlr_xwayland_surface_configure(x, g.x as i16, g.y as i16, w as u16, h as u16);
            }
        }
    }
}

fn create_tree(v: *mut View, content: impl FnOnce(*mut wlr_scene_tree)) {
    let s = srv();
    unsafe {
        let parent = if (*v).unmanaged {
            s.trees[T_UNMANAGED]
        } else {
            s.workspaces.list[s.workspaces.current].windows
        };
        let tree = wlr_scene_tree_create(parent);
        (*tree).node.data = v as *mut c_void;
        (*v).ws = s.workspaces.current;
        content(tree);
        if !(*v).unmanaged {
            for b in (*v).border.iter_mut() {
                *b = wlr_scene_rect_create(tree, 0, 0, deco::INACTIVE_BORDER.as_ptr());
            }
            (*v).title = Some(TitleBar::new(tree));
        }
        (*v).tree = tree;
    }
}

fn output_scale(v: *mut View) -> f64 {
    unsafe {
        let o = (*v).output;
        if o.is_null() { 1.0 } else { (*(*o).wlr).scale as f64 }
    }
}

/// Bring the title bar up to date if anything it shows changed. Windows on hidden
/// workspaces wait until theirs is shown (`workspace_shown`).
fn refresh_title(v: *mut View) {
    unsafe {
        if !(*v).mapped || !visible(v) || extents(v).1 == 0 {
            return;
        }
        let s = srv();
        let Some(bar) = (*v).title.as_mut() else { return };
        let st = TitleState {
            title: title(v),
            width: (*v).shown.width,
            scale: output_scale(v),
            active: s.focused == v,
            maximized: (*v).mode == Mode::Max,
            hover: (*v).hover,
        };
        bar.update(st, &s.cfg.font, s.cfg.active_color);
    }
}

/// Lay the window out according to its mode and tell the client its size.
pub fn place(v: *mut View) {
    let _t = perf::span("view.place");
    unsafe {
        if !(*v).mapped || (*v).unmanaged || (*v).output.is_null() {
            return;
        }
        if (*v).unplaced {
            (*v).unplaced = false;
            initial_geom(v, null_mut());
        }
        let o = &*(*v).output;
        let (b, t) = extents(v);
        let shrink = |a: wlr_box| wlr_box {
            x: a.x + b,
            y: a.y + b + t,
            width: (a.width - 2 * b).max(1),
            height: (a.height - 2 * b - t).max(1),
        };
        let u = o.usable;
        let c = match (*v).mode {
            Mode::Normal => {
                let (cw, ch) = committed_size(v);
                let g = (*v).geom;
                let (w, h) = (if cw > 0 { cw } else { g.width }, if ch > 0 { ch } else { g.height });
                // While dragging the left or top edge, keep the opposite edge still.
                let x = if (*v).resize_edges & wlr_edges_WLR_EDGE_LEFT != 0 {
                    g.x + g.width - w
                } else {
                    g.x
                };
                let y = if (*v).resize_edges & wlr_edges_WLR_EDGE_TOP != 0 {
                    g.y + g.height - h
                } else {
                    g.y
                };
                wlr_box {
                    x,
                    y,
                    width: w,
                    height: h,
                }
            }
            Mode::Full => o.full,
            Mode::Max => shrink(u),
            Mode::Left => shrink(wlr_box {
                width: u.width / 2,
                ..u
            }),
            Mode::Right => shrink(wlr_box {
                x: u.x + u.width / 2,
                width: u.width - u.width / 2,
                ..u
            }),
        };

        let s = srv();
        let ws = &s.workspaces.list[(*v).ws];
        let parent = if (*v).mode == Mode::Full {
            ws.fullscreen
        } else {
            ws.windows
        };
        if (*(*v).tree).node.parent != parent {
            wlr_scene_node_reparent(&mut (*(*v).tree).node, parent);
            // That put it on top. Clicks go by the order of `s.views`, so stack it by that.
            let above = s.views.iter().take_while(|&&x| x != v);
            if let Some(&a) = above.filter(|&&x| (*(*x).tree).node.parent == parent).last() {
                wlr_scene_node_place_below(&mut (*(*v).tree).node, &mut (*(*a).tree).node);
            }
        }
        wlr_scene_node_set_position(&mut (*(*v).tree).node, c.x, c.y);
        (*v).shown = c;

        let (w, h) = (c.width, c.height);
        let rects = [
            (-b, -t - b, w + 2 * b, b),
            (-b, h, w + 2 * b, b),
            (-b, -t, b, h + t),
            (w, -t, b, h + t),
        ];
        for (r, (x, y, rw, rh)) in (*v).border.iter().zip(rects) {
            wlr_scene_node_set_enabled(&mut (**r).node, b > 0);
            wlr_scene_node_set_position(&mut (**r).node, x, y);
            wlr_scene_rect_set_size(*r, rw, rh);
        }
        if let Some(bar) = &(*v).title {
            wlr_scene_node_set_enabled(&mut (*bar.tree).node, t > 0);
            wlr_scene_node_set_position(&mut (*bar.tree).node, 0, -t);
        }
        refresh_title(v);

        let max = (*v).mode == Mode::Max;
        match (*v).shell {
            Shell::Xdg(tl) => {
                if (*v).mode != Mode::Normal {
                    wlr_xdg_toplevel_set_size(tl, w, h);
                }
                let edges = match (*v).mode {
                    Mode::Max | Mode::Full => 15,
                    Mode::Left => wlr_edges_WLR_EDGE_TOP | wlr_edges_WLR_EDGE_BOTTOM | wlr_edges_WLR_EDGE_LEFT,
                    Mode::Right => wlr_edges_WLR_EDGE_TOP | wlr_edges_WLR_EDGE_BOTTOM | wlr_edges_WLR_EDGE_RIGHT,
                    Mode::Normal => 0,
                };
                // Each of these sends a configure, and clients may draw again for every one.
                let full = (*v).mode == Mode::Full;
                let known = (*tl).scheduled;
                if known.tiled != edges {
                    wlr_xdg_toplevel_set_tiled(tl, edges);
                }
                if known.maximized != max {
                    wlr_xdg_toplevel_set_maximized(tl, max);
                }
                if known.fullscreen != full {
                    wlr_xdg_toplevel_set_fullscreen(tl, full);
                }
            }
            Shell::X11(x) => {
                if (*v).mode != Mode::Normal || (*x).x as i32 != c.x || (*x).y as i32 != c.y {
                    wlr_xwayland_surface_configure(x, c.x as i16, c.y as i16, w as u16, h as u16);
                }
                // Stays set in fullscreen: if it changed while wlroots handles a client's
                // fullscreen request, wlroots would report a maximize request as well.
                let max = max || ((*v).mode == Mode::Full && (*v).restore == Mode::Max);
                wlr_xwayland_surface_set_maximized(x, max, max);
                wlr_xwayland_surface_set_fullscreen(x, (*v).mode == Mode::Full);
            }
        }

        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_set_maximized((*v).foreign, max);
            wlr_foreign_toplevel_handle_v1_set_fullscreen((*v).foreign, (*v).mode == Mode::Full);
            if (*v).foreign_output != o.wlr {
                if !(*v).foreign_output.is_null() {
                    wlr_foreign_toplevel_handle_v1_output_leave((*v).foreign, (*v).foreign_output);
                }
                wlr_foreign_toplevel_handle_v1_output_enter((*v).foreign, o.wlr);
                (*v).foreign_output = o.wlr;
            }
        }
    }
}

/// Assign `v` to an output, or to none (null). `place` lays it out there.
pub fn set_output(v: *mut View, o: *mut output::Output) {
    unsafe {
        (*v).output = o;
        // `place` does nothing without an output, so leave the old one here.
        if o.is_null() && !(*v).foreign_output.is_null() {
            wlr_foreign_toplevel_handle_v1_output_leave((*v).foreign, (*v).foreign_output);
            (*v).foreign_output = null_mut();
        }
    }
}

pub fn set_mode(v: *mut View, mode: Mode) {
    if unsafe { (*v).mode } != mode {
        end_grab_of(v);
        change_mode(v, mode);
    }
}

/// `set_mode` to another mode, leaving a grab on `v` going.
fn change_mode(v: *mut View, mode: Mode) {
    unsafe {
        // `geom` is what the resize asked for, which is what to return to.
        (*v).settling = None;
        (*v).resize_edges = 0;
        let old = (*v).mode;
        if mode == Mode::Full {
            (*v).restore = old;
        }
        (*v).mode = mode;
        if mode == Mode::Normal {
            request_size(v, (*v).geom.width, (*v).geom.height);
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

pub fn toggle_maximize(v: *mut View) {
    let m = unsafe {
        if (*v).mode == Mode::Max {
            Mode::Normal
        } else {
            Mode::Max
        }
    };
    set_mode(v, m);
}

/// The mode after a request to maximize or unmaximize a window in `mode`.
fn maximized(mode: Mode, on: bool) -> Mode {
    match mode {
        _ if on => Mode::Max,
        Mode::Max => Mode::Normal,
        m => m,
    }
}

/// A client or a panel asks to maximize or unmaximize `v`. While it is
/// fullscreen, that only changes the mode it returns to.
fn request_maximize(v: *mut View, on: bool) {
    unsafe {
        if (*v).mode == Mode::Full {
            (*v).restore = maximized((*v).restore, on);
        } else {
            set_mode(v, maximized((*v).mode, on));
        }
    }
}

/// Super+Down: restore a maximized or snapped window, minimize a normal one.
pub fn restore_or_minimize(v: *mut View) {
    if unsafe { (*v).mode } == Mode::Normal {
        minimize(v, true);
    } else {
        set_mode(v, Mode::Normal);
    }
}

pub fn close(v: *mut View) {
    unsafe {
        match (*v).shell {
            Shell::Xdg(t) => wlr_xdg_toplevel_send_close(t),
            Shell::X11(x) => wlr_xwayland_surface_close(x),
        }
    }
}

pub fn minimize(v: *mut View, on: bool) {
    let s = srv();
    unsafe {
        if (*v).minimized == on || !(*v).mapped {
            return;
        }
        if on {
            end_grab_of(v);
        }
        (*v).minimized = on;
        wlr_scene_node_set_enabled(&mut (*(*v).tree).node, !on);
        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_set_minimized((*v).foreign, on);
        }
        if let Shell::X11(x) = (*v).shell {
            wlr_xwayland_surface_set_minimized(x, on);
        }
        if on && s.focused == v {
            set_active(v, false);
            s.focused = null_mut();
            focus_next();
        }
    }
    input::refresh_pointer();
}

/// Give focus to the most recent window on the current workspace that is not minimized.
pub fn focus_next() {
    let s = srv();
    match s
        .views
        .iter()
        .copied()
        .find(|&v| visible(v) && unsafe { !(*v).minimized })
    {
        Some(v) => focus(v),
        None => {
            if s.focused_layer.is_null() {
                input::keyboard_clear();
            }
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
        let color = if on { s.cfg.active_color } else { deco::INACTIVE_BORDER };
        for r in (*v).border {
            if !r.is_null() {
                wlr_scene_rect_set_color(r, color.as_ptr());
            }
        }
        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_set_activated((*v).foreign, on);
        }
    }
    refresh_title(v);
}

/// Raise `v`, make it the active window and give it the keyboard, showing its
/// workspace if it is on another one.
pub fn focus(v: *mut View) {
    let _t = perf::span("view.focus");
    let s = srv();
    unsafe {
        if !(*v).mapped {
            return;
        }
        if (*v).unmanaged {
            focus_unmanaged(v);
            return;
        }
        let revealed = !visible(v);
        if revealed {
            workspace::reveal((*v).ws);
        }
        if (*v).minimized {
            minimize(v, false);
        }
        if s.focused != v {
            let prev = s.focused;
            s.focused = v;
            if !prev.is_null() {
                set_active(prev, false);
            }
            set_active(v, true);
        }
        s.views.retain(|&x| x != v);
        s.views.insert(0, v);
        wlr_scene_node_raise_to_top(&mut (*(*v).tree).node);
        if revealed {
            workspace_shown();
            input::refresh_pointer();
        }
        if layer::exclusive_focus() {
            return;
        }
        s.focused_layer = null_mut();
        input::keyboard_enter(surface(v));
    }
}

/// Give an override-redirect window the keyboard if it wants it. It never
/// becomes the active window.
fn focus_unmanaged(v: *mut View) {
    unsafe {
        if let Shell::X11(x) = (*v).shell
            && wlr_xwayland_surface_override_redirect_wants_focus(x)
        {
            input::keyboard_enter((*x).surface);
        }
    }
}

/// Give the keyboard back to the focused layer surface or window.
fn refocus() {
    let s = srv();
    if !s.focused_layer.is_null() {
        layer::focus(s.focused_layer);
    } else if !s.focused.is_null() {
        input::keyboard_enter(surface(s.focused));
    } else {
        input::keyboard_clear();
    }
}

/// Take the focus from the focused window without giving it to another.
pub fn unfocus() {
    let s = srv();
    let v = s.focused;
    if !v.is_null() {
        s.focused = null_mut();
        set_active(v, false);
    }
}

/// Whether `v` is on the workspace being shown.
pub fn visible(v: *mut View) -> bool {
    unsafe { (*v).ws == srv().workspaces.current }
}

/// The current workspace was just shown: bring the title bars that changed
/// while it was hidden up to date.
pub fn workspace_shown() {
    for &v in &srv().views {
        if visible(v) {
            refresh_title(v);
        }
    }
}

/// Move `v` to workspace `n`, on top of the windows there. The workspace being
/// shown stays; `v` gets the focus if that is where it went.
pub fn send_to_workspace(v: *mut View, n: usize) {
    let s = srv();
    unsafe {
        if n >= s.workspaces.list.len() || (*v).ws == n {
            return;
        }
        end_grab_of(v);
        switcher::remove(v);
        (*v).ws = n;
        // A minimized window is raised when it comes back.
        if !(*v).minimized {
            s.views.retain(|&x| x != v);
            s.views.insert(0, v);
        }
        place(v);
        if s.focused == v {
            unfocus();
            focus_next();
        } else if visible(v) && !(*v).minimized {
            focus(v);
        }
    }
    input::refresh_pointer();
}

/// The window with its frame, as last laid out.
pub fn frame_box(v: *mut View) -> wlr_box {
    let (b, t) = extents(v);
    let c = unsafe { (*v).shown };
    wlr_box {
        x: c.x - b,
        y: c.y - t - b,
        width: c.width + 2 * b,
        height: c.height + t + 2 * b,
    }
}

/// The title, or the app id of a window without one.
pub fn label(v: *mut View) -> String {
    let t = title(v);
    if t.is_empty() { app_id(v) } else { t }
}

/// The application's icon, `px` pixels large.
pub fn icon(v: *mut View, px: i32) -> Option<Rc<deco::Icon>> {
    srv().icons.get(app_id(v), px)
}

pub fn is_unmanaged(v: *mut View) -> bool {
    unsafe { (*v).unmanaged }
}

pub fn is_minimized(v: *mut View) -> bool {
    unsafe { (*v).minimized }
}

pub fn set_hover(v: *mut View, b: Option<Button>) {
    unsafe {
        if (*v).hover != b {
            (*v).hover = b;
            refresh_title(v);
        }
    }
}

/// Which part of `v`'s frame is at a layout point.
pub fn region(v: *mut View, lx: f64, ly: f64) -> Region {
    unsafe {
        let (b, t) = extents(v);
        if t == 0 || (*v).minimized || !visible(v) {
            return Region::None;
        }
        let c = (*v).shown;
        let (x, y) = (lx.floor() as i32, ly.floor() as i32);
        let m = RESIZE_MARGIN + b;
        if x < c.x - m || x >= c.x + c.width + m || y < c.y - t - m || y >= c.y + c.height + m {
            return Region::None;
        }
        if (*v).mode == Mode::Normal {
            let mut e = 0;
            if x < c.x {
                e |= wlr_edges_WLR_EDGE_LEFT;
            }
            if x >= c.x + c.width {
                e |= wlr_edges_WLR_EDGE_RIGHT;
            }
            if y < c.y - t + 4 {
                e |= wlr_edges_WLR_EDGE_TOP;
            }
            if y >= c.y + c.height {
                e |= wlr_edges_WLR_EDGE_BOTTOM;
            }
            if e & (wlr_edges_WLR_EDGE_LEFT | wlr_edges_WLR_EDGE_RIGHT) != 0 {
                if y < c.y - t + CORNER {
                    e |= wlr_edges_WLR_EDGE_TOP;
                }
                if y >= c.y + c.height - CORNER {
                    e |= wlr_edges_WLR_EDGE_BOTTOM;
                }
            }
            if e & (wlr_edges_WLR_EDGE_TOP | wlr_edges_WLR_EDGE_BOTTOM) != 0 {
                if x < c.x + CORNER {
                    e |= wlr_edges_WLR_EDGE_LEFT;
                }
                if x >= c.x + c.width - CORNER {
                    e |= wlr_edges_WLR_EDGE_RIGHT;
                }
            }
            if e != 0 {
                // A click on the top few pixels of a button still hits the button.
                let on_button = y >= c.y - t && deco::button_at(x - c.x, c.width).is_some();
                if !(e == wlr_edges_WLR_EDGE_TOP && on_button) {
                    return Region::Edge(e);
                }
            }
        }
        if y >= c.y - t && y < c.y && x >= c.x && x < c.x + c.width {
            return match deco::button_at(x - c.x, c.width) {
                Some(btn) => Region::Button(btn),
                None => Region::Title,
            };
        }
        Region::None
    }
}

/// The topmost window whose frame (including the invisible resize margin) is at a point.
pub fn frame_at(lx: f64, ly: f64) -> Option<(*mut View, Region)> {
    for &v in &srv().views {
        let r = region(v, lx, ly);
        if r != Region::None {
            return Some((v, r));
        }
    }
    None
}

/// For Super+right-drag: the edges nearest to the pointer.
pub fn nearest_edges(v: *mut View, lx: f64, ly: f64) -> u32 {
    unsafe {
        let c = (*v).shown;
        let h = if (lx as i32) < c.x + c.width / 2 {
            wlr_edges_WLR_EDGE_LEFT
        } else {
            wlr_edges_WLR_EDGE_RIGHT
        };
        let vert = if (ly as i32) < c.y + c.height / 2 {
            wlr_edges_WLR_EDGE_TOP
        } else {
            wlr_edges_WLR_EDGE_BOTTOM
        };
        h | vert
    }
}

pub fn press_button(v: *mut View, b: Button) {
    match b {
        Button::Minimize => minimize(v, true),
        Button::Maximize => toggle_maximize(v),
        Button::Close => close(v),
    }
}

// ---------------------------------------------------------------- move / resize

pub struct Grab {
    view: *mut View,
    /// 0 for a move, otherwise the edges being dragged.
    edges: u32,
    cx: f64,
    cy: f64,
    start: wlr_box,
    /// A move of a maximized window starts only once the pointer really moves.
    armed: bool,
    /// The button whose release ends the grab; without one, any does.
    button: Option<u32>,
    /// The pointer moved, but the client has not been asked for the new size yet.
    due: bool,
}

pub fn start_grab(v: *mut View, edges: u32, button: Option<u32>) {
    let s = srv();
    unsafe {
        if (*v).mode == Mode::Full || (edges != 0 && (*v).mode != Mode::Normal) {
            return;
        }
        end_grab();
        settle(v);
        if edges != 0 {
            (*v).resize_edges = edges;
            (*v).geom = (*v).shown;
            if let Shell::Xdg(t) = (*v).shell {
                wlr_xdg_toplevel_set_resizing(t, true);
            }
        }
        s.grab = Some(Grab {
            view: v,
            edges,
            cx: (*s.cursor).x,
            cy: (*s.cursor).y,
            start: (*v).geom,
            armed: (*v).mode != Mode::Normal,
            button,
            due: false,
        });
    }
}

pub fn grab_motion() {
    let s = srv();
    let Some(g) = s.grab.as_mut() else { return };
    let v = g.view;
    unsafe {
        let (cx, cy) = ((*s.cursor).x, (*s.cursor).y);
        let (dx, dy) = ((cx - g.cx) as i32, (cy - g.cy) as i32);
        if g.edges == 0 {
            if g.armed {
                if dx.abs() < 4 && dy.abs() < 4 {
                    return;
                }
                // Dragging a maximized window's title bar restores it under the pointer.
                g.armed = false;
                let w = (*v).geom.width;
                (*v).geom.x = cx as i32 - w / 2;
                (*v).geom.y = cy as i32 + TITLE_H / 2;
                g.start = (*v).geom;
                g.cx = cx;
                g.cy = cy;
                change_mode(v, Mode::Normal);
                return;
            }
            (*v).geom.x = g.start.x + dx;
            (*v).geom.y = g.start.y + dy;
            place(v);
            return;
        }
        g.due = true;
        if output::is_on((*v).output) {
            // One size per frame is all that can be seen: `resize_for_frame` asks for it.
            wlr_output_schedule_frame((*(*v).output).wlr);
        } else {
            resize_to_pointer();
        }
    }
}

/// A frame of `o` begins. If the pointer has moved in a resize there, ask the
/// client for the new size and return true.
pub fn resize_for_frame(o: *mut output::Output) -> bool {
    let grab = srv().grab.as_ref();
    let due = grab.is_some_and(|g| g.due && unsafe { (*g.view).output } == o);
    if due {
        resize_to_pointer();
    }
    due
}

fn resize_to_pointer() {
    let s = srv();
    let Some(g) = s.grab.as_mut() else { return };
    g.due = false;
    let v = g.view;
    unsafe {
        let dx = ((*s.cursor).x - g.cx) as i32;
        let dy = ((*s.cursor).y - g.cy) as i32;
        let (min_w, min_h) = min_size(v);
        let mut b = g.start;
        if g.edges & wlr_edges_WLR_EDGE_LEFT != 0 {
            let w = (g.start.width - dx).max(min_w);
            b.x = g.start.x + g.start.width - w;
            b.width = w;
        }
        if g.edges & wlr_edges_WLR_EDGE_RIGHT != 0 {
            b.width = (g.start.width + dx).max(min_w);
        }
        if g.edges & wlr_edges_WLR_EDGE_TOP != 0 {
            let h = (g.start.height - dy).max(min_h);
            b.y = g.start.y + g.start.height - h;
            b.height = h;
        }
        if g.edges & wlr_edges_WLR_EDGE_BOTTOM != 0 {
            b.height = (g.start.height + dy).max(min_h);
        }
        (*v).geom = b;
        request_size(v, b.width, b.height);
        place(v);
    }
}

/// Whether there is a grab that the release of `btn` ends.
pub fn grab_ends_with(btn: u32) -> bool {
    let grab = srv().grab.as_ref();
    grab.is_some_and(|g| g.button.is_none_or(|b| b == btn))
}

pub fn end_grab() {
    let s = srv();
    unsafe {
        if s.grab.as_ref().is_some_and(|g| g.due && (*g.view).mapped) {
            resize_to_pointer();
        }
        let Some(g) = s.grab.take() else { return };
        if g.edges != 0 {
            match (*g.view).shell {
                Shell::Xdg(t) => (*g.view).settling = Some(wlr_xdg_toplevel_set_resizing(t, false)),
                Shell::X11(_) => settle(g.view),
            }
        }
    }
}

/// Forget the resize that ended last: the window is as large as it shows.
fn settle(v: *mut View) {
    unsafe {
        (*v).settling = None;
        if (*v).resize_edges != 0 {
            (*v).resize_edges = 0;
            (*v).geom = (*v).shown;
        }
    }
}

/// End the current grab if it is on `v`.
fn end_grab_of(v: *mut View) {
    if srv().grab.as_ref().is_some_and(|g| g.view == v) {
        end_grab();
    }
}

// ---------------------------------------------------------------- map / unmap

/// Initial position and size of a normal window: centered on its parent or its
/// output, and shrunk to fit the usable area.
fn initial_geom(v: *mut View, parent: *mut View) {
    unsafe {
        let o = &*(*v).output;
        let u = o.usable;
        let (b, t) = extents(v);
        // A window that starts maximized restores to two thirds of the screen.
        let (cw, ch) = if (*v).mode == Mode::Normal {
            committed_size(v)
        } else {
            (u.width * 2 / 3, u.height * 2 / 3)
        };
        let (mut w, mut h) = (if cw > 0 { cw } else { 800 }, if ch > 0 { ch } else { 600 });
        let (fit_w, fit_h) = (u.width - 2 * b, u.height - 2 * b - t);
        let resized = w > fit_w || h > fit_h;
        w = w.min(fit_w).max(1);
        h = h.min(fit_h).max(1);
        let area = if !parent.is_null() && (*parent).mapped {
            (*parent).shown
        } else {
            u
        };
        let mut x = area.x + (area.width - w) / 2;
        let mut y = area.y + (area.height - h + t) / 2;
        x = x.clamp(u.x + b, (u.x + u.width - w - b).max(u.x + b));
        y = y.clamp(u.y + b + t, (u.y + u.height - h - b).max(u.y + b + t));
        (*v).geom = wlr_box {
            x,
            y,
            width: w,
            height: h,
        };
        if resized && (*v).mode == Mode::Normal {
            request_size(v, w, h);
        }
    }
}

fn map(v: *mut View, parent: *mut View) {
    let _t = perf::span("view.map");
    let s = srv();
    unsafe {
        (*v).mapped = true;
        (*v).minimized = false;
        (*v).ws = s.workspaces.current;
        // The output may have gone away or been turned off since it was chosen.
        if !output::is_on((*v).output) {
            (*v).output = output::at_cursor();
        }
        if (*v).unmanaged {
            if let Shell::X11(x) = (*v).shell {
                wlr_scene_node_set_position(&mut (*(*v).tree).node, (*x).x as i32, (*x).y as i32);
            }
            focus_unmanaged(v);
            return;
        }
        (*v).unplaced = (*v).output.is_null();
        if !(*v).unplaced {
            initial_geom(v, parent);
        }
        wlr_scene_node_set_enabled(&mut (*(*v).tree).node, true);
        s.views.insert(0, v);

        let f = wlr_foreign_toplevel_handle_v1_create(s.foreign_mgr);
        (*v).foreign = f;
        (*v).foreign_output = null_mut();
        update_title(v);
        (*v).foreign_ls.add(&mut (*f).events.request_activate, move |_| {
            // Panels have no request for a menu, so a right click that activates asks for ours.
            if input::take_panel_right_click() {
                menu::open(v);
            } else {
                focus(v);
            }
        });
        (*v).foreign_ls.add(&mut (*f).events.request_close, move |_| close(v));
        (*v).foreign_ls.add(&mut (*f).events.request_minimize, move |data| {
            let ev = data as *mut wlr_foreign_toplevel_handle_v1_minimized_event;
            if (*ev).minimized {
                minimize(v, true);
            } else {
                focus(v);
            }
        });
        (*v).foreign_ls.add(&mut (*f).events.request_maximize, move |data| {
            let ev = data as *mut wlr_foreign_toplevel_handle_v1_maximized_event;
            request_maximize(v, (*ev).maximized);
        });
        (*v).foreign_ls.add(&mut (*f).events.request_fullscreen, move |data| {
            let ev = data as *mut wlr_foreign_toplevel_handle_v1_fullscreen_event;
            if (*ev).fullscreen != ((*v).mode == Mode::Full) {
                toggle_fullscreen(v);
            }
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
        end_grab_of(v);
        settle(v);
        if (*v).unmanaged {
            if (*s.seat).keyboard_state.focused_surface == surface(v) {
                refocus();
            }
            return;
        }
        wlr_scene_node_set_enabled(&mut (*(*v).tree).node, false);
        s.views.retain(|&x| x != v);
        switcher::remove(v);
        menu::remove(v);
        if s.hovered == v {
            s.hovered = null_mut();
            (*v).hover = None;
        }
        (*v).foreign_ls.unlink_all();
        (*v).foreign_ls = Listeners::default();
        if !(*v).foreign.is_null() {
            wlr_foreign_toplevel_handle_v1_destroy((*v).foreign);
            (*v).foreign = null_mut();
        }
        if s.focused == v {
            s.focused = null_mut();
            focus_next();
        }
    }
    input::refresh_pointer();
}

fn update_title(v: *mut View) {
    unsafe {
        refresh_title(v);
        if (*v).foreign.is_null() {
            return;
        }
        let t = CString::new(title(v)).unwrap_or_default();
        let a = CString::new(app_id(v)).unwrap_or_default();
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

/// Honor a client that asks to draw its own decorations; everyone else gets ours.
fn set_deco_mode(v: *mut View, d: *mut wlr_xdg_toplevel_decoration_v1) {
    unsafe {
        if !(*(*(*d).toplevel).base).initialized {
            return;
        }
        let csd =
            (*d).requested_mode == wlr_xdg_toplevel_decoration_v1_mode_WLR_XDG_TOPLEVEL_DECORATION_V1_MODE_CLIENT_SIDE;
        (*v).xdg_ssd = !csd;
        wlr_xdg_toplevel_decoration_v1_set_mode(
            d,
            if csd {
                wlr_xdg_toplevel_decoration_v1_mode_WLR_XDG_TOPLEVEL_DECORATION_V1_MODE_CLIENT_SIDE
            } else {
                wlr_xdg_toplevel_decoration_v1_mode_WLR_XDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE
            },
        );
        place(v);
    }
}

fn xdg_parent(t: *mut wlr_xdg_toplevel) -> *mut View {
    unsafe {
        let p = (*t).parent;
        if p.is_null() {
            null_mut()
        } else {
            (*(*p).base).data as *mut View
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
                } else if (*t).requested.maximized {
                    Mode::Max
                } else {
                    Mode::Normal
                };
                wlr_xdg_toplevel_set_wm_capabilities(
                    t,
                    wlr_xdg_toplevel_wm_capabilities_WLR_XDG_TOPLEVEL_WM_CAPABILITIES_FULLSCREEN
                        | wlr_xdg_toplevel_wm_capabilities_WLR_XDG_TOPLEVEL_WM_CAPABILITIES_MAXIMIZE
                        | wlr_xdg_toplevel_wm_capabilities_WLR_XDG_TOPLEVEL_WM_CAPABILITIES_MINIMIZE
                        | wlr_xdg_toplevel_wm_capabilities_WLR_XDG_TOPLEVEL_WM_CAPABILITIES_WINDOW_MENU,
                );
                if !(*v).xdg_deco.is_null() {
                    set_deco_mode(v, (*v).xdg_deco);
                }
                if (*v).mode == Mode::Normal || (*v).output.is_null() {
                    wlr_xdg_surface_schedule_configure(base);
                } else {
                    // Configure the final size before the first frame, so it is drawn once.
                    (*v).mapped = true;
                    place(v);
                    (*v).mapped = false;
                }
            } else if (*v).mapped && (*v).mode == Mode::Normal {
                let g = (*base).geometry;
                if g.width != (*v).shown.width || g.height != (*v).shown.height {
                    place(v);
                }
                // Serials wrap around.
                let answered = |n: u32| (*base).current.configure_serial.wrapping_sub(n) as i32 >= 0;
                if (*v).settling.is_some_and(answered) {
                    settle(v);
                }
            }
        });
        (*v).ls.add(&mut (*surf).events.map, move |_| map(v, xdg_parent(t)));
        (*v).ls.add(&mut (*surf).events.unmap, move |_| unmap(v));
        (*v).ls.add(&mut (*t).events.destroy, move |_| destroy(v));
        (*v).ls.add(&mut (*t).events.request_fullscreen, move |_| {
            if (*v).mapped {
                if (*t).requested.fullscreen != ((*v).mode == Mode::Full) {
                    toggle_fullscreen(v);
                    return;
                }
            }
            if (*base).initialized {
                wlr_xdg_surface_schedule_configure(base);
            }
        });
        (*v).ls.add(&mut (*t).events.request_maximize, move |_| {
            if (*v).mapped {
                request_maximize(v, (*t).requested.maximized);
            }
            // The client gets a configure even if nothing changed.
            if (*base).initialized {
                wlr_xdg_surface_schedule_configure(base);
            }
        });
        (*v).ls
            .add(&mut (*t).events.request_minimize, move |_| minimize(v, true));
        (*v).ls.add(&mut (*t).events.request_move, move |_| {
            if (*v).mapped && (*srv().seat).pointer_state.button_count > 0 {
                start_grab(v, 0, input::client_button());
            }
        });
        (*v).ls.add(&mut (*t).events.request_resize, move |data| {
            let ev = data as *mut wlr_xdg_toplevel_resize_event;
            if (*v).mapped && (*srv().seat).pointer_state.button_count > 0 {
                start_grab(v, (*ev).edges, input::client_button());
            }
        });
        (*v).ls.add(&mut (*t).events.request_show_window_menu, move |_| {
            if (*v).mapped {
                menu::open(v);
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
                } else if (*x).maximized_horz && (*x).maximized_vert {
                    Mode::Max
                } else {
                    Mode::Normal
                };
                let p = (*x).parent;
                let parent = if p.is_null() {
                    null_mut()
                } else {
                    (*p).data as *mut View
                };
                map(v, parent);
            });
            (*v).surface_ls.add(&mut (*surf).events.unmap, move |_| {
                unmap(v);
                if !(*v).tree.is_null() {
                    wlr_scene_node_destroy(&mut (*(*v).tree).node);
                    (*v).tree = null_mut();
                    (*v).title = None;
                    (*v).border = [null_mut(); 4];
                }
            });
        });
        (*x).data = v as *mut c_void;
        (*v).ls.add(&mut (*x).events.dissociate, move |_| {
            (*v).surface_ls.unlink_all();
            (*v).surface_ls = Listeners::default();
        });
        (*v).ls.add(&mut (*x).events.destroy, move |_| destroy(v));
        (*v).ls.add(&mut (*x).events.request_configure, move |data| {
            let ev = data as *mut wlr_xwayland_surface_configure_event;
            if !(*v).mapped || (*v).unmanaged {
                wlr_xwayland_surface_configure(x, (*ev).x, (*ev).y, (*ev).width, (*ev).height);
            } else if (*v).mode == Mode::Normal {
                (*v).geom.width = (*ev).width as i32;
                (*v).geom.height = (*ev).height as i32;
                request_size(v, (*v).geom.width, (*v).geom.height);
                place(v);
            } else {
                place(v);
            }
        });
        (*v).ls.add(&mut (*x).events.set_geometry, move |_| {
            if (*v).mapped && (*v).unmanaged {
                wlr_scene_node_set_position(&mut (*(*v).tree).node, (*x).x as i32, (*x).y as i32);
            } else if (*v).mapped && (*v).mode == Mode::Normal {
                place(v);
            }
        });
        (*v).ls.add(&mut (*x).events.set_decorations, move |_| place(v));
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
        (*v).ls.add(&mut (*x).events.request_maximize, move |_| {
            if (*v).mapped && !(*v).unmanaged {
                request_maximize(v, (*x).maximized_horz && (*x).maximized_vert);
            }
        });
        (*v).ls.add(&mut (*x).events.request_minimize, move |data| {
            let ev = data as *mut wlr_xwayland_minimize_event;
            if (*v).mapped && !(*v).unmanaged {
                minimize(v, (*ev).minimize);
            }
        });
        (*v).ls.add(&mut (*x).events.request_move, move |_| {
            if (*v).mapped && !(*v).unmanaged {
                start_grab(v, 0, input::client_button());
            }
        });
        (*v).ls.add(&mut (*x).events.request_resize, move |data| {
            let ev = data as *mut wlr_xwayland_resize_event;
            if (*v).mapped && !(*v).unmanaged {
                start_grab(v, (*ev).edges, input::client_button());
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

/// The window whose surface is `surface`, if it is a toplevel.
fn view_of_surface(surface: *mut wlr_surface) -> *mut View {
    unsafe {
        let t = wlr_xdg_toplevel_try_from_wlr_surface(surface);
        if t.is_null() {
            null_mut()
        } else {
            (*(*t).base).data as *mut View
        }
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
            (*v).xdg_deco = d;
            (*v).deco_ls
                .add(&mut (*d).events.request_mode, move |_| set_deco_mode(v, d));
            (*v).deco_ls.add(&mut (*d).events.destroy, move |_| {
                (*v).xdg_deco = null_mut();
                (*v).xdg_ssd = false;
                (*v).deco_ls.unlink_all();
            });
            set_deco_mode(v, d);
        });

        // GTK 3 asks through the KDE protocol; by default it then leaves decorations to us.
        let kde = wlr_server_decoration_manager_create(s.display);
        wlr_server_decoration_manager_set_default_mode(
            kde,
            wlr_server_decoration_manager_mode_WLR_SERVER_DECORATION_MANAGER_MODE_SERVER,
        );
        s.ls.add(&mut (*kde).events.new_decoration, |data| {
            let d = data as *mut wlr_server_decoration;
            let surface = (*d).surface;
            let ls = Box::into_raw(Box::new(Listeners::default()));
            let update = move || {
                #[allow(static_mut_refs)]
                let list = &mut KDE_SSD;
                list.retain(|&x| x != surface);
                if (*d).mode == wlr_server_decoration_manager_mode_WLR_SERVER_DECORATION_MANAGER_MODE_SERVER {
                    list.push(surface);
                }
                let v = view_of_surface(surface);
                if !v.is_null() {
                    place(v);
                }
            };
            update();
            (*ls).add(&mut (*d).events.mode, move |_| update());
            (*ls).add(&mut (*d).events.destroy, move |_| {
                #[allow(static_mut_refs)]
                KDE_SSD.retain(|&x| x != surface);
                (*ls).unlink_all();
                crate::defer_drop(Box::from_raw(ls));
            });
        });

        let activation = wlr_xdg_activation_v1_create(s.display);
        s.ls.add(&mut (*activation).events.request_activate, |data| {
            let ev = data as *mut wlr_xdg_activation_v1_request_activate_event;
            let v = view_of_surface((*ev).surface);
            if !v.is_null() {
                focus(v);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmaximizing_keeps_a_window_that_is_not_maximized() {
        assert!(maximized(Mode::Max, false) == Mode::Normal);
        assert!(maximized(Mode::Left, false) == Mode::Left);
        assert!(maximized(Mode::Right, false) == Mode::Right);
        assert!(maximized(Mode::Left, true) == Mode::Max);
    }
}
