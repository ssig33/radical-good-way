//! Screen captures into shared memory (grim, wf-recorder, ...). wlroots makes
//! everything wait while it reads the pixels back. Here the GPU copies them to
//! memory of ours on its own time, and a thread writes them to the client's.
//! wlroots does the rest, and also the copying where this one does not apply.

use crate::ffi::*;
use crate::listener::{Listeners, list_iter};
use crate::{perf, srv};
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::mem::{offset_of, replace, transmute};
use std::ptr::{null, null_mut};

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglMakeCurrent(display: *mut c_void, draw: *mut c_void, read: *mut c_void, context: *mut c_void) -> c_uint;
    fn eglGetProcAddress(name: *const c_char) -> *const c_void;
}

#[link(name = "GLESv2")]
unsafe extern "C" {
    fn glGenBuffers(n: c_int, buffers: *mut c_uint);
    fn glBindBuffer(target: c_uint, buffer: c_uint);
    fn glDeleteBuffers(n: c_int, buffers: *const c_uint);
    fn glMapBufferRange(target: c_uint, offset: isize, len: isize, access: c_uint) -> *mut c_void;
    fn glBindFramebuffer(target: c_uint, framebuffer: c_uint);
    fn glReadPixels(x: c_int, y: c_int, w: c_int, h: c_int, format: c_uint, kind: c_uint, data: *mut c_void);
    fn glFlush();
}

const GL_FRAMEBUFFER: c_uint = 0x8D40;
const GL_PIXEL_PACK_BUFFER: c_uint = 0x88EB;
const GL_RGBA: c_uint = 0x1908;
const GL_BGRA: c_uint = 0x80E1;
const GL_UNSIGNED_BYTE: c_uint = 0x1401;
/// Read, persistent, coherent: mapped once, read while GL knows it as mapped.
const GL_MAP: c_uint = 0x1 | 0x40 | 0x80;
const EGL_SYNC_NATIVE_FENCE: c_uint = 0x3144;

const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258;
const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;
const DRM_FORMAT_XBGR8888: u32 = 0x3432_4258;
const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241;

/// Extension functions.
struct Gl {
    buffer_storage: unsafe extern "C" fn(c_uint, isize, *const c_void, c_uint),
    create_sync: unsafe extern "C" fn(*mut c_void, c_uint, *const c_int) -> *mut c_void,
    destroy_sync: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_uint,
    dup_fence: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
}

/// Pixels on their way to a client.
struct Copy {
    pixels: c_uint,
    /// Told whether the client has the pixels.
    done: Box<dyn FnOnce(bool)>,
}

/// What the writer thread needs to know about a copy.
#[repr(C)]
struct Job {
    fence: c_int,
    file: c_int,
    data: *const c_void,
    len: usize,
    offset: i64,
}

/// The thread that writes pixels to clients, and the copies it has yet to finish, in order.
struct Writer {
    /// Where it takes a `Job` from.
    jobs: c_int,
    copies: VecDeque<Copy>,
}

impl Writer {
    fn start() -> Option<Writer> {
        unsafe {
            let (mut jobs, mut finished) = ([0; 2], [0; 2]);
            if libc::pipe2(jobs.as_mut_ptr(), libc::O_CLOEXEC) != 0
                || libc::pipe2(finished.as_mut_ptr(), libc::O_CLOEXEC) != 0
            {
                return None;
            }
            let ends = Box::into_raw(Box::new([jobs[0], finished[1]]));
            let mut thread = std::mem::zeroed();
            if libc::pthread_create(&mut thread, null(), write_all, ends as *mut c_void) != 0 {
                return None;
            }
            wl_event_loop_add_fd(
                srv().event_loop,
                finished[0],
                WL_EVENT_READABLE,
                Some(written),
                null_mut(),
            );
            Some(Writer {
                jobs: jobs[1],
                copies: VecDeque::new(),
            })
        }
    }
}

/// The writer thread. For each job it answers with a byte: whether it worked.
extern "C" fn write_all(ends: *mut c_void) -> *mut c_void {
    unsafe {
        let [jobs, finished] = *Box::from_raw(ends as *mut [c_int; 2]);
        // Closing a client's file may free its memory, which takes long. Holding
        // on to the last ones for a moment keeps that out of the main thread.
        let mut files = [-1; 16];
        let mut n = 0;
        loop {
            if !wait(jobs, if n > 0 { 1000 } else { -1 }) {
                for f in &mut files[..n.min(16)] {
                    libc::close(replace(f, -1));
                }
                n = 0;
                continue;
            }
            let mut job: Job = std::mem::zeroed();
            libc::read(jobs, &raw mut job as *mut c_void, size_of::<Job>());
            wait(job.fence, -1);
            libc::close(job.fence);
            // Not through a mapping: the client may have made the file shorter.
            let mut done = 0;
            while done < job.len {
                let r = libc::pwrite(job.file, job.data.add(done), job.len - done, job.offset + done as i64);
                if r <= 0 {
                    break;
                }
                done += r as usize;
            }
            let ok = done == job.len;
            libc::write(finished, &raw const ok as *const c_void, 1);
            libc::close(replace(&mut files[n % 16], job.file));
            n += 1;
        }
    }
}

/// Wait until `fd` is readable. Returns false after `timeout` milliseconds.
unsafe fn wait(fd: c_int, timeout: c_int) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        match unsafe { libc::poll(&mut p, 1, timeout) } {
            0 => return false,
            1 => return true,
            _ => {}
        }
    }
}

type CopyFrame = unsafe extern "C" fn(
    *mut wlr_ext_image_capture_source_v1,
    *mut wlr_ext_image_copy_capture_frame_v1,
    *mut wlr_ext_image_capture_source_v1_frame_event,
);

pub struct Capture {
    /// What copying takes, if the renderer has it.
    gl: Option<Gl>,
    /// Started by the first copy.
    writer: Option<Writer>,
    screencopy: *mut wlr_screencopy_manager_v1,
    /// The output commit being handled. `copy_frame` is called during one.
    commit: *const wlr_output_event_commit,
    /// Frames of ext-image-copy-capture being copied.
    frames: Vec<*mut wlr_ext_image_copy_capture_frame_v1>,
    /// The functions of a capture source that shows an output, with our `copy_frame`.
    source_impl: wlr_ext_image_capture_source_v1_interface,
    /// wlroots' `copy_frame`.
    copy_frame: Option<CopyFrame>,
}

impl Capture {
    pub fn new(display: *mut wl_display, renderer: *mut wlr_renderer) -> Capture {
        unsafe {
            Capture {
                gl: load_gl(renderer),
                writer: None,
                screencopy: wlr_screencopy_manager_v1_create(display),
                commit: null(),
                frames: Vec::new(),
                source_impl: wlr_ext_image_capture_source_v1_interface::default(),
                copy_frame: None,
            }
        }
    }
}

pub fn init() {
    let s = srv();
    unsafe {
        let ext = wlr_ext_image_copy_capture_manager_v1_create(s.display, 1);
        wlr_ext_output_image_capture_source_manager_v1_create(s.display, 1);
        s.ls.add(&mut (*ext).events.new_session, |data| {
            let source = (*(data as *mut wlr_ext_image_copy_capture_session_v1)).source;
            if wlr_output_try_from_ext_image_capture_source_v1(source).is_null() {
                return;
            }
            let c = &mut srv().capture;
            if c.copy_frame.is_none() {
                c.source_impl = *(*source).impl_;
                c.copy_frame = c.source_impl.copy_frame.replace(copy_frame);
            }
            (*source).impl_ = &c.source_impl;
        });
    }
}

unsafe fn load_gl(renderer: *mut wlr_renderer) -> Option<Gl> {
    unsafe {
        if !wlr_renderer_is_gles2(renderer)
            || !wlr_gles2_renderer_check_ext(renderer, c"GL_EXT_buffer_storage".as_ptr())
            || !wlr_gles2_renderer_check_ext(renderer, c"GL_EXT_read_format_bgra".as_ptr())
        {
            return None;
        }
        let find = |name: &CStr| Some(eglGetProcAddress(name.as_ptr())).filter(|p| !p.is_null());
        Some(Gl {
            buffer_storage: transmute::<*const c_void, _>(find(c"glBufferStorageEXT")?),
            create_sync: transmute::<*const c_void, _>(find(c"eglCreateSyncKHR")?),
            destroy_sync: transmute::<*const c_void, _>(find(c"eglDestroySyncKHR")?),
            dup_fence: transmute::<*const c_void, _>(find(c"eglDupNativeFenceFDANDROID")?),
        })
    }
}

/// Run `f` with the renderer's GL context and its display.
unsafe fn with_context<T>(f: impl FnOnce(*mut c_void) -> T) -> T {
    unsafe {
        let egl = wlr_gles2_renderer_get_egl(srv().renderer);
        let display = wlr_egl_get_display(egl);
        eglMakeCurrent(display, null_mut(), null_mut(), wlr_egl_get_context(egl));
        let r = f(display);
        eglMakeCurrent(display, null_mut(), null_mut(), null_mut());
        r
    }
}

/// Start copying `area` of `src` to the client's `dst`. Returns `None`, and
/// never calls `done`, if that cannot be done here.
unsafe fn start(
    src: *mut wlr_buffer,
    area: wlr_box,
    dst: *mut wlr_buffer,
    done: impl FnOnce(bool) + 'static,
) -> Option<()> {
    let _t = perf::span("capture.start");
    unsafe {
        let Capture { gl, writer, .. } = &mut srv().capture;
        let gl = gl.as_ref()?;
        let mut shm = wlr_shm_attributes::default();
        if !wlr_buffer_get_shm(dst, &mut shm)
            || (shm.width, shm.height) != (area.width, area.height)
            || shm.stride != area.width * 4
        {
            return None;
        }
        let format = match shm.format {
            DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 => GL_BGRA,
            DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => GL_RGBA,
            _ => return None,
        };
        let framebuffer = wlr_gles2_renderer_get_buffer_fbo(srv().renderer, src);
        if framebuffer == 0 {
            return None;
        }

        if writer.is_none() {
            *writer = Writer::start();
        }
        let writer = writer.as_mut()?;

        let len = shm.stride as usize * area.height as usize;
        let mut pixels = 0;
        let (data, fence) = with_context(|display| {
            glGenBuffers(1, &mut pixels);
            glBindBuffer(GL_PIXEL_PACK_BUFFER, pixels);
            (gl.buffer_storage)(GL_PIXEL_PACK_BUFFER, len as isize, null(), GL_MAP);
            let data = glMapBufferRange(GL_PIXEL_PACK_BUFFER, 0, len as isize, GL_MAP);
            glBindFramebuffer(GL_FRAMEBUFFER, framebuffer);
            glReadPixels(
                area.x,
                area.y,
                area.width,
                area.height,
                format,
                GL_UNSIGNED_BYTE,
                null_mut(),
            );
            glBindFramebuffer(GL_FRAMEBUFFER, 0);
            glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);
            let sync = (gl.create_sync)(display, EGL_SYNC_NATIVE_FENCE, null());
            glFlush();
            let fence = (gl.dup_fence)(display, sync);
            (gl.destroy_sync)(display, sync);
            (data, fence)
        });
        if data.is_null() || fence < 0 {
            with_context(|_| glDeleteBuffers(1, &pixels));
            return None;
        }
        writer.copies.push_back(Copy {
            pixels,
            done: Box::new(done),
        });
        let job = Job {
            fence,
            file: libc::fcntl(shm.fd, libc::F_DUPFD_CLOEXEC, 0),
            data,
            len,
            offset: shm.offset,
        };
        libc::write(writer.jobs, &raw const job as *const c_void, size_of::<Job>());
        Some(())
    }
}

unsafe extern "C" fn written(finished: c_int, _: u32, _: *mut c_void) -> c_int {
    let mut ok = 0u8;
    unsafe { libc::read(finished, &raw mut ok as *mut c_void, 1) };
    let writer = &mut srv().capture.writer;
    if let Some(c) = writer.as_mut().and_then(|w| w.copies.pop_front()) {
        unsafe { with_context(|_| glDeleteBuffers(1, &c.pixels)) };
        (c.done)(ok != 0);
    }
    0
}

unsafe fn no_damage() -> pixman_region32_t {
    let mut r = pixman_region32_t::default();
    unsafe { pixman_region32_init(&mut r) };
    r
}

/// Add `more` to `region`, freeing it.
unsafe fn add_damage(region: *mut pixman_region32_t, mut more: pixman_region32_t) {
    unsafe {
        pixman_region32_union(region, region, &more);
        pixman_region32_fini(&mut more);
    }
}

// ---------------------------------------------------- ext-image-copy-capture

/// A client's frame wants what was just committed.
unsafe extern "C" fn copy_frame(
    source: *mut wlr_ext_image_capture_source_v1,
    frame: *mut wlr_ext_image_copy_capture_frame_v1,
    event: *mut wlr_ext_image_capture_source_v1_frame_event,
) {
    struct Copying {
        /// Null once it is gone.
        frame: *mut wlr_ext_image_copy_capture_frame_v1,
        /// What changed since the client's last frame, up to this one.
        damage: pixman_region32_t,
        ls: Listeners,
    }
    let capture = &mut srv().capture;
    unsafe {
        if capture.frames.contains(&frame) {
            return;
        }
        let commit = capture.commit;
        let (output, when, src) = ((*commit).output, (*commit).when, (*(*commit).state).buffer);
        let c = Box::into_raw(Box::new(Copying {
            frame,
            damage: no_damage(),
            ls: Listeners::default(),
        }));
        let done = move |ok| {
            let mut c = Box::from_raw(c);
            if c.frame.is_null() {
                return;
            }
            c.ls.unlink_all();
            srv().capture.frames.retain(|&f| f != frame);
            // The frame does not have what changed since it was taken.
            let session = (*frame).WLR_PRIVATE.session;
            let newer = replace(&mut (*session).WLR_PRIVATE.damage, c.damage);
            if ok {
                wlr_ext_image_copy_capture_frame_v1_ready(frame, (*output).transform, &when);
            } else {
                wlr_ext_image_copy_capture_frame_v1_fail(frame, 0);
            }
            add_damage(&mut (*session).WLR_PRIVATE.damage, newer);
        };
        let all = wlr_box {
            x: 0,
            y: 0,
            width: (*src).width,
            height: (*src).height,
        };
        if start(src, all, (*frame).buffer, done).is_none() {
            drop(Box::from_raw(c));
            if let Some(f) = capture.copy_frame {
                f(source, frame, event);
            }
            return;
        }
        capture.frames.push(frame);
        (*c).damage = replace(&mut (*(*frame).WLR_PRIVATE.session).WLR_PRIVATE.damage, no_damage());
        (*c).ls.add(&mut (*frame).events.destroy, move |_| {
            srv().capture.frames.retain(|&f| f != frame);
            add_damage(&mut (*(*frame).WLR_PRIVATE.session).WLR_PRIVATE.damage, (*c).damage);
            (*c).frame = null_mut();
            (*c).ls.unlink_all();
        });
    }
}

// ------------------------------------------------------------ wlr-screencopy

/// What wlroots 0.20 keeps per client and output (`struct screencopy_damage`).
#[repr(C)]
struct ScreencopyDamage {
    link: wl_list,
    output: *mut wlr_output,
    damage: pixman_region32_t,
}

/// `output` is showing a new buffer. Has to run before wlroots' own listeners.
pub unsafe fn committed(event: *const wlr_output_event_commit) {
    unsafe {
        srv().capture.commit = event;
        let (output, state) = ((*event).output, &*(*event).state);
        if state.committed & wlr_output_state_field_WLR_OUTPUT_STATE_BUFFER == 0 {
            return;
        }
        for frame in frames() {
            let f = &mut *frame;
            if f.output != output || f.buffer.is_null() || f.buffer_cap != wlr_buffer_cap_WLR_BUFFER_CAP_DATA_PTR {
                continue;
            }
            if f.data.is_null() {
                start_shot(frame, state.buffer, (*event).when);
                continue;
            }
            let newer = f.data as *mut pixman_region32_t;
            if state.committed & wlr_output_state_field_WLR_OUTPUT_STATE_DAMAGE != 0 {
                pixman_region32_union(newer, newer, &state.damage);
            } else {
                pixman_region32_union_rect(newer, newer, 0, 0, (*output).width as u32, (*output).height as u32);
            }
        }
    }
}

unsafe fn frames() -> impl Iterator<Item = *mut wlr_screencopy_frame_v1> {
    unsafe {
        list_iter(
            &mut (*srv().capture.screencopy).frames,
            offset_of!(wlr_screencopy_frame_v1, link),
        )
    }
}

unsafe fn damage_of(client: *mut wlr_screencopy_v1_client, output: *mut wlr_output) -> Option<*mut ScreencopyDamage> {
    unsafe {
        list_iter::<ScreencopyDamage>(&mut (*client).damages, offset_of!(ScreencopyDamage, link))
            .find(|&d| (*d).output == output)
    }
}

unsafe fn start_shot(frame: *mut wlr_screencopy_frame_v1, src: *mut wlr_buffer, when: timespec) {
    unsafe {
        let f = &mut *frame;
        let b = f.box_;
        let (width, height) = ((*src).width, (*src).height);
        let inside = b.x >= 0 && b.y >= 0 && b.x + b.width <= width && b.y + b.height <= height;
        // Without changes the frame waits for some.
        let unchanged =
            |d: Option<*mut ScreencopyDamage>| d.is_some_and(|d| pixman_region32_not_empty(&(*d).damage) == 0);
        if !inside || f.with_damage && unchanged(damage_of(f.client, f.output)) {
            return;
        }
        // What changes until it is copied. The `data` of the frame points here.
        let newer = Box::into_raw(Box::new(no_damage()));
        let done = move |ok| {
            let alive = frames().any(|f| f == frame && (*f).data == newer as *mut c_void);
            let mut newer = Box::from_raw(newer);
            if alive {
                finish_shot(frame, if ok { (width, height) } else { (0, 0) }, when, &newer);
            }
            pixman_region32_fini(&mut *newer);
        };
        if start(src, b, f.buffer, done).is_some() {
            f.data = newer as *mut c_void;
            wl_list_remove(&mut f.WLR_PRIVATE.output_commit.link);
            wl_list_init(&mut f.WLR_PRIVATE.output_commit.link);
        } else {
            drop(Box::from_raw(newer));
        }
    }
}

/// Let wlroots finish `frame` as if the commit it was taken from happened now,
/// with a renderer that has nothing left to do. A size too small for the frame
/// makes it fail.
unsafe fn finish_shot(
    frame: *mut wlr_screencopy_frame_v1,
    size: (c_int, c_int),
    when: timespec,
    newer: &pixman_region32_t,
) {
    unsafe extern "C" fn texture(_: *mut wlr_renderer, _: *mut wlr_buffer) -> *mut wlr_texture {
        &raw mut TEXTURE
    }
    unsafe extern "C" fn read(_: *mut wlr_texture, _: *const wlr_texture_read_pixels_options) -> bool {
        true
    }
    unsafe extern "C" fn destroy(_: *mut wlr_texture) {}
    static RENDERER_IMPL: wlr_renderer_impl = wlr_renderer_impl {
        get_texture_formats: None,
        get_render_formats: None,
        destroy: None,
        get_drm_fd: None,
        texture_from_buffer: Some(texture),
        begin_buffer_pass: None,
        render_timer_create: None,
    };
    static TEXTURE_IMPL: wlr_texture_impl = wlr_texture_impl {
        update_from_buffer: None,
        read_pixels: Some(read),
        preferred_read_format: None,
        destroy: Some(destroy),
    };
    static mut TEXTURE: wlr_texture = wlr_texture {
        impl_: &TEXTURE_IMPL,
        width: 0,
        height: 0,
        renderer: null_mut(),
    };
    unsafe {
        let f = &mut *frame;
        let (client, output, with_damage) = (f.client, f.output, f.with_damage);
        // Finishing the last frame of a client that let go of the manager frees it.
        let client_stays = (*client).ref_ > 1;
        let mut renderer = wlr_renderer::default();
        renderer.WLR_PRIVATE.impl_ = &RENDERER_IMPL;
        let mut src = wlr_buffer {
            width: size.0,
            height: size.1,
            ..Default::default()
        };
        let state = wlr_output_state {
            committed: wlr_output_state_field_WLR_OUTPUT_STATE_BUFFER,
            buffer: &mut src,
            ..Default::default()
        };
        let mut event = wlr_output_event_commit {
            output,
            when,
            state: &state,
        };
        let real = replace(&mut (*output).renderer, &mut renderer);
        if let Some(commit) = f.WLR_PRIVATE.output_commit.notify {
            commit(&mut f.WLR_PRIVATE.output_commit, &raw mut event as *mut c_void);
        }
        (*output).renderer = real;
        // The client does not have what changed since the frame was taken.
        if with_damage && client_stays {
            if let Some(d) = damage_of(client, output) {
                pixman_region32_union(&mut (*d).damage, &(*d).damage, newer);
            }
        }
    }
}
