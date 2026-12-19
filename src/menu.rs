//! The window menu: opened by a right click on a title bar or by an activation
//! that a right click on a panel's taskbar caused. While it is up, it has the
//! pointer; a click outside or any key closes it.

use crate::ffi::*;
use crate::{T_SWITCHER, deco, input, output, perf, srv, switcher, view};
use std::ptr::null_mut;

const WIDTH: i32 = 220;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Workspace(usize),
    Minimize,
    Maximize,
    Fullscreen,
    Close,
}

pub struct Menu {
    view: *mut view::View,
    actions: Vec<Action>,
    selected: Option<usize>,
    /// A button went down inside the menu; releasing it on a row chooses that row.
    armed: bool,
    /// The rows, without the border.
    area: wlr_box,
    scale: f64,
    tree: *mut wlr_scene_tree,
    list: *mut wlr_scene_buffer,
}

fn actions(workspaces: usize) -> Vec<Action> {
    // With a single workspace there is nowhere to move a window to.
    let n = if workspaces > 1 { workspaces } else { 0 };
    let mut a: Vec<_> = (0..n).map(Action::Workspace).collect();
    a.extend([Action::Minimize, Action::Maximize, Action::Fullscreen, Action::Close]);
    a
}

fn label(v: *mut view::View, a: Action) -> String {
    let mode = unsafe { (*v).mode };
    match a {
        Action::Workspace(n) => return format!("Move to workspace {}", n + 1),
        Action::Minimize => "Minimize",
        Action::Maximize if mode == view::Mode::Max => "Restore",
        Action::Maximize => "Maximize",
        Action::Fullscreen if mode == view::Mode::Full => "Leave fullscreen",
        Action::Fullscreen => "Fullscreen",
        Action::Close => "Close",
    }
    .into()
}

/// Whether choosing `a` would do something.
fn enabled(v: *mut view::View, a: Action) -> bool {
    match a {
        Action::Workspace(n) => unsafe { (*v).ws != n },
        Action::Minimize => !view::is_minimized(v),
        _ => true,
    }
}

/// Where a menu of `w` by `h` opened at (`x`, `y`) goes so that it and its border stay in `a`.
fn place(x: i32, y: i32, w: i32, h: i32, a: wlr_box) -> wlr_box {
    let b = deco::BORDER;
    wlr_box {
        x: x.min(a.x + a.width - w - b).max(a.x + b),
        y: y.min(a.y + a.height - h - b).max(a.y + b),
        width: w,
        height: h,
    }
}

/// The row at a layout point.
fn row_at(area: wlr_box, cx: f64, cy: f64) -> Option<usize> {
    let (x, y) = (cx.floor() as i32 - area.x, cy.floor() as i32 - area.y);
    let inside = x >= 0 && x < area.width && y >= 0 && y < area.height;
    inside.then_some((y / deco::TITLE_H) as usize)
}

/// Open the menu of `v` at the pointer.
pub fn open(v: *mut view::View) {
    let o = output::at_cursor();
    if o.is_null() {
        return;
    }
    close();
    switcher::cancel();
    view::end_grab();
    let s = srv();
    let actions = actions(s.workspaces.list.len());
    unsafe {
        let (x, y) = ((*s.cursor).x as i32, (*s.cursor).y as i32);
        let area = place(x, y, WIDTH, actions.len() as i32 * deco::TITLE_H, (*o).usable);
        let tree = wlr_scene_tree_create(s.trees[T_SWITCHER]);
        let b = deco::BORDER;
        let frame = wlr_scene_rect_create(
            tree,
            area.width + 2 * b,
            area.height + 2 * b,
            deco::INACTIVE_BORDER.as_ptr(),
        );
        wlr_scene_node_set_position(&mut (*frame).node, -b, -b);
        wlr_scene_node_set_position(&mut (*tree).node, area.x, area.y);
        let m = s.menu.insert(Menu {
            view: v,
            actions,
            selected: None,
            armed: false,
            area,
            scale: (*(*o).wlr).scale as f64,
            tree,
            list: wlr_scene_buffer_create(tree, null_mut()),
        });
        draw(m);
    }
    input::refresh_pointer();
}

fn draw(m: &Menu) {
    let _t = perf::span("menu.draw");
    let s = srv();
    let rows: Vec<deco::Row> = m
        .actions
        .iter()
        .enumerate()
        .map(|(i, &a)| deco::Row {
            icon: None,
            text: label(m.view, a),
            selected: m.selected == Some(i),
            dim: !enabled(m.view, a),
        })
        .collect();
    unsafe {
        let buf = deco::render_list(&rows, m.area.width, m.scale, &s.cfg.font, s.cfg.active_color, false);
        wlr_scene_buffer_set_buffer(m.list, buf);
        wlr_buffer_drop(buf);
        wlr_scene_buffer_set_dest_size(m.list, m.area.width, m.area.height);
    }
}

pub fn close() {
    if let Some(m) = srv().menu.take() {
        unsafe { wlr_scene_node_destroy(&mut (*m.tree).node) };
    }
}

/// The pointer is at a layout point. Returns false if there is no menu.
pub fn motion(cx: f64, cy: f64) -> bool {
    let Some(m) = srv().menu.as_mut() else { return false };
    let sel = row_at(m.area, cx, cy).filter(|&i| enabled(m.view, m.actions[i]));
    if m.selected != sel {
        m.selected = sel;
        draw(m);
    }
    true
}

/// A button went down. Returns true if it was inside the menu; otherwise the
/// menu closes and the click goes on to what is under it.
pub fn press(cx: f64, cy: f64) -> bool {
    let Some(m) = srv().menu.as_mut() else { return false };
    if row_at(m.area, cx, cy).is_some() {
        m.armed = true;
        return true;
    }
    close();
    input::refresh_pointer();
    false
}

/// A button went up: carry out the row under the pointer if the press was inside too.
pub fn release(cx: f64, cy: f64) {
    let Some(m) = srv().menu.as_mut() else { return };
    if !std::mem::take(&mut m.armed) {
        return;
    }
    let v = m.view;
    let Some(a) = row_at(m.area, cx, cy).map(|i| m.actions[i]).filter(|&a| enabled(v, a)) else {
        return;
    };
    close();
    match a {
        Action::Workspace(n) => view::send_to_workspace(v, n),
        Action::Minimize => view::minimize(v, true),
        Action::Maximize => view::toggle_maximize(v),
        Action::Fullscreen => view::toggle_fullscreen(v),
        Action::Close => view::close(v),
    }
    input::refresh_pointer();
}

/// `v` is going away.
pub fn remove(v: *mut view::View) {
    if srv().menu.as_ref().is_some_and(|m| m.view == v) {
        close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: wlr_box = wlr_box {
        x: 100,
        y: 0,
        width: 1000,
        height: 700,
    };

    #[test]
    fn workspaces_are_listed_when_there_are_several() {
        assert_eq!(actions(1).len(), 4);
        assert_eq!(actions(4).len(), 8);
        assert_eq!(actions(2)[1], Action::Workspace(1));
    }

    #[test]
    fn menu_stays_in_the_usable_area() {
        let at = |x, y| {
            let b = place(x, y, 220, 224, AREA);
            (b.x, b.y)
        };
        assert_eq!(at(300, 200), (300, 200));
        // Opened from a panel below the usable area.
        assert_eq!(at(1090, 720), (879, 475));
        assert_eq!(at(0, -5), (101, 1));
    }

    #[test]
    fn rows() {
        let a = place(300, 200, 220, 224, AREA);
        assert_eq!(row_at(a, 300.0, 200.0), Some(0));
        assert_eq!(row_at(a, 519.9, 423.9), Some(7));
        assert_eq!(row_at(a, 299.9, 210.0), None);
        assert_eq!(row_at(a, 310.0, 424.0), None);
    }
}
