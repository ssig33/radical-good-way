//! Safe-ish glue between `wl_signal` and Rust closures.

use crate::ffi::{wl_list, wl_list_insert, wl_list_remove, wl_listener, wl_signal};
use std::ffi::c_void;
use std::ptr::null_mut;

#[repr(C)]
pub struct Listener {
    raw: wl_listener,
    linked: bool,
    cb: Box<dyn FnMut(*mut c_void)>,
}

unsafe extern "C" fn trampoline(l: *mut wl_listener, data: *mut c_void) {
    // `raw` is the first field of the repr(C) struct.
    let me = l as *mut Listener;
    unsafe { ((*me).cb)(data) }
}

impl Listener {
    pub fn unlink(&mut self) {
        if self.linked {
            unsafe { wl_list_remove(&mut self.raw.link) };
            self.linked = false;
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.unlink();
    }
}

/// Attach `cb` to `signal`. The listener stays attached until the box is dropped or unlinked.
pub fn listen(signal: *mut wl_signal, cb: impl FnMut(*mut c_void) + 'static) -> Box<Listener> {
    let mut l = Box::new(Listener {
        raw: wl_listener {
            link: wl_list {
                prev: null_mut(),
                next: null_mut(),
            },
            notify: Some(trampoline),
        },
        linked: true,
        cb: Box::new(cb),
    });
    unsafe { wl_list_insert((*signal).listener_list.prev, &mut l.raw.link) };
    l
}

/// A set of listeners owned by one object.
#[derive(Default)]
pub struct Listeners(Vec<Box<Listener>>);

impl Listeners {
    pub const fn new() -> Listeners {
        Listeners(Vec::new())
    }
    pub fn add(&mut self, signal: *mut wl_signal, cb: impl FnMut(*mut c_void) + 'static) {
        self.0.push(listen(signal, cb));
    }
    pub fn unlink_all(&mut self) {
        for l in &mut self.0 {
            l.unlink();
        }
    }
}

/// Iterate a `wl_list` whose elements embed the link at byte offset `offset`.
pub unsafe fn list_iter<T>(head: *mut wl_list, offset: usize) -> impl Iterator<Item = *mut T> {
    let mut cur = unsafe { (*head).next };
    std::iter::from_fn(move || {
        if cur == head {
            return None;
        }
        let item = unsafe { (cur as *mut u8).sub(offset) as *mut T };
        cur = unsafe { (*cur).next };
        Some(item)
    })
}
