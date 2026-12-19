//! Workspaces: a fixed number of them, named 1, 2, ..., shared by all outputs.
//! Each has its own scene trees for normal and fullscreen windows, so a switch
//! only turns two pairs of trees off and on. Panels see them through
//! ext-workspace-v1 (waybar's `ext/workspaces`) and can switch with it.

use crate::ffi::*;
use crate::listener::list_iter;
use crate::{T_FULLSCREEN, T_WINDOWS, input, menu, perf, srv, switcher, view};
use std::ffi::CString;
use std::mem::offset_of;
use std::ptr::null_mut;

pub struct Workspace {
    /// Children of `T_WINDOWS` and `T_FULLSCREEN`.
    pub windows: *mut wlr_scene_tree,
    pub fullscreen: *mut wlr_scene_tree,
    handle: *mut wlr_ext_workspace_handle_v1,
}

pub struct Workspaces {
    pub list: Vec<Workspace>,
    pub current: usize,
    group: *mut wlr_ext_workspace_group_handle_v1,
}

impl Workspaces {
    pub const fn new() -> Workspaces {
        Workspaces {
            list: Vec::new(),
            current: 0,
            group: null_mut(),
        }
    }
}

/// Turn workspace `n` on and the current one off, without touching focus.
fn show(n: usize) {
    menu::close();
    let ws = &mut srv().workspaces;
    unsafe {
        let old = &ws.list[ws.current];
        wlr_scene_node_set_enabled(&mut (*old.windows).node, false);
        wlr_scene_node_set_enabled(&mut (*old.fullscreen).node, false);
        wlr_ext_workspace_handle_v1_set_active(old.handle, false);
        let new = &ws.list[n];
        wlr_scene_node_set_enabled(&mut (*new.windows).node, true);
        wlr_scene_node_set_enabled(&mut (*new.fullscreen).node, true);
        wlr_ext_workspace_handle_v1_set_active(new.handle, true);
    }
    ws.current = n;
}

/// Show workspace `n` and focus its most recent window.
pub fn switch(n: usize) {
    let _t = perf::span("workspace.switch");
    let s = srv();
    if n >= s.workspaces.list.len() || n == s.workspaces.current {
        return;
    }
    switcher::cancel();
    view::end_grab();
    show(n);
    view::unfocus();
    view::focus_next();
    view::workspace_shown();
    input::refresh_pointer();
}

/// Show workspace `n` for a window on it that is about to get focus.
pub fn reveal(n: usize) {
    switcher::cancel();
    view::end_grab();
    show(n);
}

pub fn output_added(o: *mut wlr_output) {
    unsafe { wlr_ext_workspace_group_handle_v1_output_enter(srv().workspaces.group, o) };
}

pub fn init() {
    let s = srv();
    unsafe {
        let mgr = wlr_ext_workspace_manager_v1_create(s.display, 1);
        let group = wlr_ext_workspace_group_handle_v1_create(mgr, 0);
        s.workspaces.group = group;
        for i in 0..s.cfg.workspaces {
            let name = CString::new((i + 1).to_string()).unwrap();
            let handle = wlr_ext_workspace_handle_v1_create(
                mgr,
                name.as_ptr(),
                ext_workspace_handle_v1_workspace_capabilities_EXT_WORKSPACE_HANDLE_V1_WORKSPACE_CAPABILITIES_ACTIVATE,
            );
            wlr_ext_workspace_handle_v1_set_name(handle, name.as_ptr());
            wlr_ext_workspace_handle_v1_set_coordinates(handle, &(i as u32), 1);
            wlr_ext_workspace_handle_v1_set_group(handle, group);
            wlr_ext_workspace_handle_v1_set_active(handle, i == 0);
            let ws = Workspace {
                windows: wlr_scene_tree_create(s.trees[T_WINDOWS]),
                fullscreen: wlr_scene_tree_create(s.trees[T_FULLSCREEN]),
                handle,
            };
            wlr_scene_node_set_enabled(&mut (*ws.windows).node, i == 0);
            wlr_scene_node_set_enabled(&mut (*ws.fullscreen).node, i == 0);
            s.workspaces.list.push(ws);
        }
        s.ls.add(&mut (*mgr).events.commit, |data| {
            let ev = data as *mut wlr_ext_workspace_v1_commit_event;
            let off = offset_of!(wlr_ext_workspace_v1_request, link);
            // Of several activations in one commit, the last one wins.
            let mut target = None;
            for r in list_iter::<wlr_ext_workspace_v1_request>((*ev).requests, off) {
                if (*r).type_ != wlr_ext_workspace_v1_request_type_WLR_EXT_WORKSPACE_V1_REQUEST_ACTIVATE {
                    continue;
                }
                let h = (*r).__bindgen_anon_1.activate.workspace;
                if let Some(i) = srv().workspaces.list.iter().position(|w| w.handle == h) {
                    target = Some(i);
                }
            }
            if let Some(i) = target {
                switch(i);
            }
        });
    }
}

/// The workspace reached by a digit-row key, by position so that Shift and the
/// layout do not change it: 1 to 9, then 0 for the tenth.
pub fn of_keycode(keycode: u32) -> Option<usize> {
    // evdev KEY_1 .. KEY_9, KEY_0
    match keycode {
        2..=10 => Some((keycode - 2) as usize),
        11 => Some(9),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::of_keycode;

    #[test]
    fn digit_row_keys() {
        assert_eq!(of_keycode(2), Some(0));
        assert_eq!(of_keycode(10), Some(8));
        assert_eq!(of_keycode(11), Some(9));
        assert_eq!(of_keycode(1), None);
        assert_eq!(of_keycode(12), None);
    }
}
