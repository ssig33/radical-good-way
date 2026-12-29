//! Alt+Tab / Super+Tab: while the modifier is held, a list of the windows on
//! the current workspace in the middle of the output and a thick outline
//! around the selected one. Releasing the modifier focuses the selected window.

use crate::ffi::*;
use crate::{T_SWITCHER, deco, input, layer, output, perf, srv, view};
use std::ptr::null_mut;

const WIDTH: i32 = 480;
const OUTLINE: i32 = 4;

pub struct Switcher {
    /// The keyboard and the modifier whose release ends the switch.
    kb: *mut wlr_keyboard,
    modifier: u32,
    /// Most recently focused first.
    views: Vec<*mut view::View>,
    selected: usize,
    /// Output the list is shown on.
    area: wlr_box,
    scale: f64,
    tree: *mut wlr_scene_tree,
    outline: [*mut wlr_scene_rect; 4],
    frame: *mut wlr_scene_rect,
    list: *mut wlr_scene_buffer,
}

/// Select the next window, showing the list if it is not up yet.
pub fn next(kb: *mut wlr_keyboard, modifier: u32) {
    let s = srv();
    if let Some(sw) = s.switcher.as_mut() {
        sw.selected = (sw.selected + 1) % sw.views.len();
        draw(sw);
        return;
    }
    let o = output::at_cursor();
    let views: Vec<_> = s.views.iter().copied().filter(|&v| view::visible(v)).collect();
    if views.is_empty() || o.is_null() {
        return;
    }
    // Without keyboard focus, no client takes the modifier's press and release for a tap.
    if !layer::exclusive_focus() {
        input::keyboard_clear();
    }
    s.icons.refresh();
    unsafe {
        let tree = wlr_scene_tree_create(s.trees[T_SWITCHER]);
        let rect = |color: [f32; 4]| wlr_scene_rect_create(tree, 0, 0, color.as_ptr());
        let sw = s.switcher.insert(Switcher {
            kb,
            modifier,
            selected: if s.focused.is_null() { 0 } else { 1 % views.len() },
            views,
            area: (*o).usable,
            scale: (*(*o).wlr).scale as f64,
            tree,
            outline: std::array::from_fn(|_| rect(s.cfg.active_color)),
            frame: rect(deco::INACTIVE_BORDER),
            list: wlr_scene_buffer_create(tree, null_mut()),
        });
        draw(sw);
    }
}

/// The rows to show when `len` do not all fit: `max` of them, including `selected`.
fn visible(len: usize, selected: usize, max: usize) -> std::ops::Range<usize> {
    let n = len.min(max.max(1));
    let first = (selected + 1).saturating_sub(n);
    first..first + n
}

/// Icons arrived: show them if the list is up.
pub fn redraw() {
    if let Some(sw) = &srv().switcher {
        draw(sw);
    }
}

fn draw(sw: &Switcher) {
    let _t = perf::span("switcher.draw");
    let s = srv();
    unsafe {
        let b = view::frame_box(sw.views[sw.selected]);
        let t = OUTLINE;
        let rects = [
            (b.x, b.y, b.width, t),
            (b.x, b.y + b.height - t, b.width, t),
            (b.x, b.y + t, t, b.height - 2 * t),
            (b.x + b.width - t, b.y + t, t, b.height - 2 * t),
        ];
        for (r, (x, y, w, h)) in sw.outline.iter().zip(rects) {
            wlr_scene_node_set_position(&mut (**r).node, x, y);
            wlr_scene_rect_set_size(*r, w.max(0), h.max(0));
        }

        let a = sw.area;
        let shown = visible(
            sw.views.len(),
            sw.selected,
            ((a.height - 2 * deco::BORDER) / deco::TITLE_H).max(1) as usize,
        );
        let icon_px = (deco::ICON as f64 * sw.scale).round() as i32;
        let rows: Vec<deco::Row> = shown
            .map(|i| deco::Row {
                icon: view::icon(sw.views[i], icon_px),
                text: view::label(sw.views[i]),
                selected: i == sw.selected,
                dim: view::is_minimized(sw.views[i]),
            })
            .collect();
        let w = WIDTH.min(a.width - 2 * deco::BORDER).max(1);
        let h = rows.len() as i32 * deco::TITLE_H;
        let (x, y) = (a.x + (a.width - w) / 2, a.y + (a.height - h) / 2);
        wlr_scene_node_set_position(&mut (*sw.frame).node, x - deco::BORDER, y - deco::BORDER);
        wlr_scene_rect_set_size(sw.frame, w + 2 * deco::BORDER, h + 2 * deco::BORDER);
        let buf = deco::render_list(&rows, w, sw.scale, &s.cfg.font, s.cfg.active_color, true);
        wlr_scene_buffer_set_buffer(sw.list, buf);
        wlr_buffer_drop(buf);
        wlr_scene_buffer_set_dest_size(sw.list, w, h);
        wlr_scene_node_set_position(&mut (*sw.list).node, x, y);
    }
    s.icons.draw_wanted();
}

fn close() -> Option<Switcher> {
    let sw = srv().switcher.take()?;
    unsafe { wlr_scene_node_destroy(&mut (*sw.tree).node) };
    deco::list_closed();
    Some(sw)
}

/// The modifiers of `kb` changed: focus the selected window once ours is released.
pub fn modifiers_changed(kb: *mut wlr_keyboard) {
    let held = |sw: &Switcher| sw.kb != kb || unsafe { wlr_keyboard_get_modifiers(kb) } & sw.modifier != 0;
    if srv().switcher.as_ref().is_none_or(held) {
        return;
    }
    if let Some(sw) = close() {
        view::focus(sw.views[sw.selected]);
        input::refresh_pointer();
    }
}

/// Close the list and give the keyboard back to whatever had it.
pub fn cancel() {
    if close().is_none() {
        return;
    }
    let s = srv();
    if !s.focused_layer.is_null() {
        layer::focus(s.focused_layer);
    } else if !s.focused.is_null() {
        input::keyboard_enter(view::surface(s.focused));
    }
}

pub fn keyboard_destroyed(kb: *mut wlr_keyboard) {
    if srv().switcher.as_ref().is_some_and(|sw| sw.kb == kb) {
        cancel();
    }
}

/// `v` is going away.
pub fn remove(v: *mut view::View) {
    let Some(sw) = srv().switcher.as_mut() else { return };
    let Some(i) = sw.views.iter().position(|&x| x == v) else {
        return;
    };
    sw.views.remove(i);
    match selection_after_removal(sw.selected, i, sw.views.len()) {
        Some(sel) => {
            sw.selected = sel;
            draw(sw);
        }
        None => cancel(),
    }
}

/// The selection after row `removed` is taken out, leaving `len` rows; `None`
/// when none are left. A removed selection at the end moves to the new last
/// row rather than wrapping to the focused window, so the switch still happens.
fn selection_after_removal(selected: usize, removed: usize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let sel = if removed < selected { selected - 1 } else { selected };
    Some(sel.min(len - 1))
}

#[cfg(test)]
mod tests {
    use super::{selection_after_removal, visible};

    #[test]
    fn all_rows_when_they_fit() {
        assert_eq!(visible(3, 2, 10), 0..3);
        assert_eq!(visible(3, 0, 3), 0..3);
    }

    #[test]
    fn selected_row_stays_visible() {
        assert_eq!(visible(10, 0, 4), 0..4);
        assert_eq!(visible(10, 3, 4), 0..4);
        assert_eq!(visible(10, 4, 4), 1..5);
        assert_eq!(visible(10, 9, 4), 6..10);
        assert_eq!(visible(10, 5, 0), 5..6);
    }

    #[test]
    fn removing_a_row_keeps_the_selected_window() {
        // [A, B, C, D] with C selected.
        assert_eq!(selection_after_removal(2, 0, 3), Some(1));
        assert_eq!(selection_after_removal(2, 1, 3), Some(1));
        assert_eq!(selection_after_removal(2, 3, 3), Some(2));
    }

    #[test]
    fn removing_the_selected_row_selects_its_neighbor() {
        // The row that moved up into its place.
        assert_eq!(selection_after_removal(1, 1, 3), Some(1));
        // The new last row, not the focused window at the top.
        assert_eq!(selection_after_removal(3, 3, 3), Some(2));
        assert_eq!(selection_after_removal(1, 1, 1), Some(0));
        assert_eq!(selection_after_removal(0, 0, 2), Some(0));
    }

    #[test]
    fn removing_the_last_row_ends_the_switch() {
        assert_eq!(selection_after_removal(0, 0, 0), None);
    }
}
