#![allow(non_upper_case_globals)]

#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    dead_code,
    unsafe_op_in_unsafe_fn,
    unnecessary_transmutes,
    clippy::all
)]
mod ffi {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}
mod capture;
mod config;
mod cursor;
mod deco;
mod fonts;
mod icon;
mod ime;
mod input;
mod layer;
mod listener;
mod menu;
mod output;
mod perf;
mod switcher;
mod view;
mod workspace;

use config::Config;
use ffi::*;
use listener::Listeners;
use std::any::Any;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::{null, null_mut};

/// Stacking order of the scene, bottom to top.
pub const T_BACKDROP: usize = 0;
pub const T_BACKGROUND: usize = 1;
pub const T_BOTTOM: usize = 2;
pub const T_WINDOWS: usize = 3;
pub const T_TOP: usize = 4;
pub const T_FULLSCREEN: usize = 5;
pub const T_UNMANAGED: usize = 6;
pub const T_OVERLAY: usize = 7;
pub const T_IME: usize = 8;
pub const T_SWITCHER: usize = 9;
pub const T_DRAG: usize = 10;
const N_TREES: usize = 11;

/// What a scene node with non-null `data` belongs to. Both `View` and
/// `LayerSurface` start with this tag.
#[repr(u8)]
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Tag {
    View,
    Layer,
}

pub struct Server {
    pub display: *mut wl_display,
    pub event_loop: *mut wl_event_loop,
    pub backend: *mut wlr_backend,
    pub session: *mut wlr_session,
    pub renderer: *mut wlr_renderer,
    pub allocator: *mut wlr_allocator,
    pub compositor: *mut wlr_compositor,
    pub scene: *mut wlr_scene,
    pub scene_layout: *mut wlr_scene_output_layout,
    pub output_layout: *mut wlr_output_layout,
    pub trees: [*mut wlr_scene_tree; N_TREES],
    pub cursor: *mut wlr_cursor,
    pub cursor_theme: cursor::Theme,
    /// xcursor name currently shown; empty while a client sets the cursor.
    pub cursor_name: &'static str,
    pub grab: Option<view::Grab>,
    /// Window whose title bar button is under the pointer.
    pub hovered: *mut view::View,
    /// Title bar button the left button went down on and has not been released from.
    pub pressed: Option<(*mut view::View, deco::Button)>,
    /// Held pointer buttons whose press we kept from clients.
    pub eaten_buttons: Vec<u32>,
    /// Last click on a title bar, for double clicks.
    pub last_title_click: (u32, *mut view::View),
    /// When the right button last went down or up in a click on a layer surface.
    pub panel_click: Option<u32>,
    pub seat: *mut wlr_seat,
    pub foreign_mgr: *mut wlr_foreign_toplevel_manager_v1,
    pub output_mgr: *mut wlr_output_manager_v1,
    pub relative_pointer_mgr: *mut wlr_relative_pointer_manager_v1,
    pub idle_notifier: *mut wlr_idle_notifier_v1,
    pub idle_inhibitors: usize,
    pub outputs: Vec<*mut output::Output>,
    /// Mapped, managed windows, most recently focused first.
    pub views: Vec<*mut view::View>,
    pub focused: *mut view::View,
    pub focused_layer: *mut layer::LayerSurface,
    /// The Alt+Tab list, while it is up.
    pub switcher: Option<switcher::Switcher>,
    /// The window menu, while it is up.
    pub menu: Option<menu::Menu>,
    /// Application icons for the Alt+Tab list.
    pub icons: icon::Cache,
    pub capture: capture::Capture,
    pub drag_icon: *mut wlr_scene_tree,
    pub keyboards: usize,
    /// Keymap of the physical keyboards, compiled when the first one appears.
    pub keymap: *mut xkb_keymap,
    /// Keys whose press went to clients.
    pub client_keys: Vec<u32>,
    pub workspaces: workspace::Workspaces,
    pub cfg: Config,
    pub ls: Listeners,
    trash: Vec<Box<dyn Any>>,
    trash_scheduled: bool,
}

static mut SERVER: *mut Server = null_mut();

/// The compositor is single-threaded and the server lives for the whole process.
pub fn srv() -> &'static mut Server {
    unsafe { &mut *SERVER }
}

/// Free `b` once the current event has been dispatched. Used for objects whose
/// listeners may still be on the stack.
pub fn defer_drop(b: Box<dyn Any>) {
    let s = srv();
    s.trash.push(b);
    if !s.trash_scheduled {
        s.trash_scheduled = true;
        unsafe extern "C" fn empty(_: *mut c_void) {
            let s = srv();
            s.trash.clear();
            s.trash_scheduled = false;
        }
        unsafe { wl_event_loop_add_idle(s.event_loop, Some(empty), null_mut()) };
    }
}

/// Run a shell command, detached from the compositor.
pub fn spawn(cmd: &str) {
    unsafe extern "C" {
        static environ: *const *mut c_char;
    }
    let Ok(line) = CString::new(cmd) else { return };
    let args = [c"sh".as_ptr(), c"-c".as_ptr(), line.as_ptr(), null()];
    // Not `Command`: it would have to fork to change the signal mask, and forking
    // takes longer the more memory is mapped, which is a lot with a GPU.
    unsafe {
        let mut attr = std::mem::zeroed();
        libc::posix_spawnattr_init(&mut attr);
        let flags = libc::POSIX_SPAWN_SETPGROUP | libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF;
        libc::posix_spawnattr_setflags(&mut attr, flags as _);
        // wl_event_loop_add_signal blocks signals and Rust ignores SIGPIPE; children must not inherit that.
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::posix_spawnattr_setsigmask(&mut attr, &set);
        libc::sigaddset(&mut set, libc::SIGPIPE);
        libc::posix_spawnattr_setsigdefault(&mut attr, &set);
        let mut pid = 0;
        let r = libc::posix_spawn(
            &mut pid,
            c"/bin/sh".as_ptr(),
            null(),
            &attr,
            args.as_ptr() as *const *mut c_char,
            environ,
        );
        libc::posix_spawnattr_destroy(&mut attr);
        if r == 0 {
            reap(pid);
        } else {
            let e = std::io::Error::from_raw_os_error(r);
            eprintln!("radical-good-way: cannot run {cmd}: {e}");
        }
    }
}

/// Collect the child `pid` when it exits, without keeping a thread waiting for it.
unsafe fn reap(pid: i32) {
    struct Running {
        pid: i32,
        source: *mut wl_event_source,
    }
    unsafe extern "C" fn exited(pidfd: i32, _: u32, data: *mut c_void) -> i32 {
        unsafe {
            let r = Box::from_raw(data as *mut Running);
            wl_event_source_remove(r.source);
            libc::close(pidfd);
            libc::waitpid(r.pid, null_mut(), 0);
        }
        0
    }
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32;
        if fd < 0 {
            return;
        }
        let r = Box::into_raw(Box::new(Running {
            pid,
            source: null_mut(),
        }));
        (*r).source = wl_event_loop_add_fd(srv().event_loop, fd, WL_EVENT_READABLE, Some(exited), r as *mut c_void);
    }
}

pub fn now() -> timespec {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    timespec {
        tv_sec: ts.tv_sec,
        tv_nsec: ts.tv_nsec,
    }
}

/// The current time in the form of input event timestamps: CLOCK_MONOTONIC
/// milliseconds, wrapping at `u32::MAX`.
pub fn now_msec() -> u32 {
    msec(&now())
}

fn msec(t: &timespec) -> u32 {
    (t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000) as u32
}

pub fn cstr(p: *const std::ffi::c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == icon::DRAW_SVG) {
        let ok = icon::draw_svgs(args, &mut std::io::stdout().lock()).is_ok();
        std::process::exit(if ok { 0 } else { 1 });
    }
    perf::init();
    let debug = std::env::var_os("RGW_DEBUG").is_some();
    unsafe {
        wlr_log_init(
            if debug {
                wlr_log_importance_WLR_DEBUG
            } else {
                wlr_log_importance_WLR_ERROR
            },
            None,
        );
    }
    let cfg = Config::load();

    unsafe { run(cfg) };
}

unsafe fn run(cfg: Config) {
    unsafe {
        let display = wl_display_create();
        let event_loop = wl_display_get_event_loop(display);
        let mut session = null_mut();
        let backend = wlr_backend_autocreate(event_loop, &mut session);
        if backend.is_null() {
            eprintln!("radical-good-way: failed to create a backend");
            std::process::exit(1);
        }
        let renderer = wlr_renderer_autocreate(backend);
        if renderer.is_null() {
            eprintln!("radical-good-way: failed to create a renderer");
            std::process::exit(1);
        }
        wlr_renderer_init_wl_shm(renderer, display);
        let allocator = wlr_allocator_autocreate(backend, renderer);

        let compositor = wlr_compositor_create(display, 6, renderer);
        wlr_subcompositor_create(display);
        wlr_data_device_manager_create(display);

        let output_layout = wlr_output_layout_create(display);
        let scene = wlr_scene_create();
        let scene_layout = wlr_scene_attach_output_layout(scene, output_layout);
        if !wlr_renderer_get_texture_formats(renderer, wlr_buffer_cap_WLR_BUFFER_CAP_DMABUF).is_null() {
            let dmabuf = wlr_linux_dmabuf_v1_create_with_renderer(display, 5, renderer);
            wlr_scene_set_linux_dmabuf_v1(scene, dmabuf);
        }
        let mut trees = [null_mut(); N_TREES];
        for t in trees.iter_mut() {
            *t = wlr_scene_tree_create(&mut (*scene).tree);
        }

        let cursor = wlr_cursor_create();
        wlr_cursor_attach_output_layout(cursor, output_layout);

        let seat = wlr_seat_create(display, c"seat0".as_ptr());

        let server = Box::new(Server {
            display,
            event_loop,
            backend,
            session,
            renderer,
            allocator,
            compositor,
            scene,
            scene_layout,
            output_layout,
            trees,
            cursor,
            cursor_theme: cursor::Theme::new(),
            cursor_name: "",
            grab: None,
            hovered: null_mut(),
            pressed: None,
            eaten_buttons: Vec::new(),
            last_title_click: (0, null_mut()),
            panel_click: None,
            seat,
            foreign_mgr: wlr_foreign_toplevel_manager_v1_create(display),
            output_mgr: wlr_output_manager_v1_create(display),
            relative_pointer_mgr: wlr_relative_pointer_manager_v1_create(display),
            idle_notifier: wlr_idle_notifier_v1_create(display),
            idle_inhibitors: 0,
            outputs: Vec::new(),
            views: Vec::new(),
            focused: null_mut(),
            focused_layer: null_mut(),
            switcher: None,
            menu: None,
            icons: icon::Cache::new(),
            capture: capture::Capture::new(display, renderer),
            drag_icon: null_mut(),
            keyboards: 0,
            keymap: null_mut(),
            client_keys: Vec::new(),
            workspaces: workspace::Workspaces::new(),
            cfg,
            ls: Listeners::default(),
            trash: Vec::new(),
            trash_scheduled: false,
        });
        SERVER = Box::into_raw(server);
        let s = srv();

        // Protocols that need nothing from us beyond existing.
        wlr_viewporter_create(display);
        wlr_presentation_create(display, backend, 2);
        wlr_single_pixel_buffer_manager_v1_create(display);
        wlr_fractional_scale_manager_v1_create(display, 1);
        wlr_primary_selection_v1_device_manager_create(display);
        wlr_data_control_manager_v1_create(display);
        wlr_ext_data_control_manager_v1_create(display, 1);
        wlr_export_dmabuf_manager_v1_create(display);
        wlr_xdg_output_manager_v1_create(display, output_layout);

        capture::init();
        workspace::init();
        output::init();
        view::init();
        layer::init();
        input::init();
        ime::init();

        // Idle inhibitors (video players etc.) keep swayidle from firing.
        let inhibit_mgr = wlr_idle_inhibit_v1_create(display);
        s.ls.add(&mut (*inhibit_mgr).events.new_inhibitor, |data| {
            let inhibitor = data as *mut wlr_idle_inhibitor_v1;
            let s = srv();
            s.idle_inhibitors += 1;
            wlr_idle_notifier_v1_set_inhibited(s.idle_notifier, true);
            let slot: *mut Option<Box<listener::Listener>> = Box::into_raw(Box::new(None));
            *slot = Some(listener::listen(&mut (*inhibitor).events.destroy, move |_| {
                let s = srv();
                s.idle_inhibitors -= 1;
                wlr_idle_notifier_v1_set_inhibited(s.idle_notifier, s.idle_inhibitors > 0);
                let mut b = Box::from_raw(slot);
                if let Some(l) = b.as_mut() {
                    l.unlink();
                }
                defer_drop(b);
            }));
        });

        let socket = wl_display_add_socket_auto(display);
        if socket.is_null() {
            eprintln!("radical-good-way: failed to open a Wayland socket");
            std::process::exit(1);
        }
        if !wlr_backend_start(backend) {
            eprintln!("radical-good-way: failed to start the backend");
            std::process::exit(1);
        }
        fonts::install(&s.cfg);
        std::env::set_var("WAYLAND_DISPLAY", cstr(socket));
        std::env::set_var("XDG_CURRENT_DESKTOP", "radical-good-way:wlroots");
        std::env::set_var("XDG_SESSION_TYPE", "wayland");
        view::init_xwayland();

        unsafe extern "C" fn on_signal(_: i32, _: *mut c_void) -> i32 {
            unsafe { wl_display_terminate(srv().display) };
            0
        }
        wl_event_loop_add_signal(event_loop, libc::SIGTERM, Some(on_signal), null_mut());
        wl_event_loop_add_signal(event_loop, libc::SIGINT, Some(on_signal), null_mut());

        if perf::enabled() {
            static mut TIMER: *mut wl_event_source = null_mut();
            unsafe extern "C" fn tick(_: *mut c_void) -> i32 {
                perf::report();
                unsafe { wl_event_source_timer_update(TIMER, 10_000) };
                0
            }
            TIMER = wl_event_loop_add_timer(event_loop, Some(tick), null_mut());
            wl_event_source_timer_update(TIMER, 10_000);
        }

        spawn(&format!(
            "dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE{} >/dev/null 2>&1",
            if fonts::installed() { " FONTCONFIG_FILE" } else { "" }
        ));
        let autostart = config::dir().join("autostart");
        if autostart.exists() {
            spawn(&format!(
                "exec /bin/sh '{}'",
                autostart.display().to_string().replace('\'', "'\\''")
            ));
        }

        wl_display_run(display);

        perf::report();
        wl_display_destroy_clients(display);
        // wlroots asserts that nothing listens to an object when it is destroyed.
        let s = srv();
        s.ls.unlink_all();
        for &o in &s.outputs {
            output::forget(o);
        }
        wlr_scene_node_destroy(&mut (*s.scene).tree.node);
        wlr_cursor_destroy(s.cursor);
        wlr_backend_destroy(s.backend);
        wl_display_destroy(display);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msec_keeps_the_sub_second_part() {
        let t = timespec {
            tv_sec: 12,
            tv_nsec: 999_999_999,
        };
        assert_eq!(msec(&t), 12_999);
    }

    #[test]
    fn msec_wraps_after_49_days() {
        let t = timespec {
            tv_sec: 4_294_968,
            tv_nsec: 5_000_000,
        };
        assert_eq!(msec(&t), 709);
    }
}
