//! Server-side title bars, the window list and the window menu, drawn with cairo and Pango (so titles in Arabic,
//! Japanese, ... are shaped and laid out right-to-left where needed) into
//! `wlr_buffer`s that the scene shows. The plain background of a title bar is a
//! rectangle in the scene; only its text and its buttons have pixels.

use crate::ffi::*;
use crate::perf;
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::null_mut;
use std::rc::Rc;

pub const TITLE_H: i32 = 28;
pub const BORDER: i32 = 1;
pub const BUTTON_W: i32 = 44;
const TEXT_X: i32 = 10;
pub const INACTIVE_BG: [f32; 4] = [0.93, 0.93, 0.93, 1.0];
pub const INACTIVE_FG: [f64; 3] = [0.45, 0.45, 0.45];
/// Minimized windows in the window list.
const DIM_FG: [f64; 3] = [0.68, 0.68, 0.68];
pub const INACTIVE_BORDER: [f32; 4] = [0.65, 0.65, 0.65, 1.0];
/// Application icons in the window list.
pub const ICON: i32 = 20;
const CLOSE_HOVER: [f64; 3] = [0.91, 0.07, 0.14];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Minimize,
    Maximize,
    Close,
}

#[allow(non_camel_case_types)]
type cairo_t = c_void;
#[allow(non_camel_case_types)]
type cairo_surface_t = c_void;

#[link(name = "cairo")]
unsafe extern "C" {
    fn cairo_image_surface_create(format: c_int, w: c_int, h: c_int) -> *mut cairo_surface_t;
    fn cairo_image_surface_create_for_data(
        data: *mut u8,
        format: c_int,
        w: c_int,
        h: c_int,
        stride: c_int,
    ) -> *mut cairo_surface_t;
    fn cairo_image_surface_get_data(s: *mut cairo_surface_t) -> *mut u8;
    fn cairo_image_surface_get_stride(s: *mut cairo_surface_t) -> c_int;
    fn cairo_surface_flush(s: *mut cairo_surface_t);
    fn cairo_surface_mark_dirty(s: *mut cairo_surface_t);
    fn cairo_surface_destroy(s: *mut cairo_surface_t);
    fn cairo_create(s: *mut cairo_surface_t) -> *mut cairo_t;
    fn cairo_destroy(cr: *mut cairo_t);
    fn cairo_scale(cr: *mut cairo_t, sx: f64, sy: f64);
    fn cairo_set_source_rgba(cr: *mut cairo_t, r: f64, g: f64, b: f64, a: f64);
    fn cairo_paint(cr: *mut cairo_t);
    fn cairo_rectangle(cr: *mut cairo_t, x: f64, y: f64, w: f64, h: f64);
    fn cairo_fill(cr: *mut cairo_t);
    fn cairo_move_to(cr: *mut cairo_t, x: f64, y: f64);
    fn cairo_line_to(cr: *mut cairo_t, x: f64, y: f64);
    fn cairo_set_line_width(cr: *mut cairo_t, w: f64);
    fn cairo_stroke(cr: *mut cairo_t);
    fn cairo_image_surface_create_from_png(path: *const c_char) -> *mut cairo_surface_t;
    fn cairo_image_surface_get_width(s: *mut cairo_surface_t) -> c_int;
    fn cairo_image_surface_get_height(s: *mut cairo_surface_t) -> c_int;
    fn cairo_set_source_surface(cr: *mut cairo_t, s: *mut cairo_surface_t, x: f64, y: f64);
    fn cairo_paint_with_alpha(cr: *mut cairo_t, alpha: f64);
    fn cairo_save(cr: *mut cairo_t);
    fn cairo_restore(cr: *mut cairo_t);
    fn cairo_identity_matrix(cr: *mut cairo_t);
}

#[repr(C)]
struct RsvgRectangle {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "pangocairo-1.0")]
#[link(name = "pango-1.0")]
#[link(name = "gobject-2.0")]
unsafe extern "C" {
    fn pango_cairo_create_layout(cr: *mut cairo_t) -> *mut c_void;
    fn pango_cairo_show_layout(cr: *mut cairo_t, layout: *mut c_void);
    fn pango_font_description_from_string(s: *const c_char) -> *mut c_void;
    fn pango_font_description_free(d: *mut c_void);
    fn pango_layout_set_font_description(l: *mut c_void, d: *const c_void);
    fn pango_layout_set_text(l: *mut c_void, text: *const c_char, len: c_int);
    fn pango_layout_set_width(l: *mut c_void, w: c_int);
    fn pango_layout_set_ellipsize(l: *mut c_void, mode: c_int);
    fn pango_layout_set_single_paragraph_mode(l: *mut c_void, on: c_int);
    fn pango_layout_get_pixel_extents(l: *mut c_void, ink: *mut PangoRectangle, logical: *mut PangoRectangle);
    fn pango_layout_is_ellipsized(l: *mut c_void) -> c_int;
    fn pango_find_base_dir(text: *const c_char, len: c_int) -> c_int;
    fn g_object_unref(o: *mut c_void);
}

#[repr(C)]
#[derive(Default)]
struct PangoRectangle {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
}

const CAIRO_FORMAT_ARGB32: c_int = 0;
const PANGO_SCALE: c_int = 1024;
const PANGO_ELLIPSIZE_END: c_int = 3;
const PANGO_DIRECTION_RTL: c_int = 1;
const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;

/// A `wlr_buffer` backed by a cairo image surface.
#[repr(C)]
struct CairoBuffer {
    base: wlr_buffer,
    surface: *mut cairo_surface_t,
    /// What the surface draws into, if it does not have pixels of its own.
    pages: Option<Pages>,
}

/// Memory for the pixels of a list. The heap would keep that much after it is freed.
struct Pages {
    ptr: *mut c_void,
    len: usize,
}

impl Pages {
    fn new(len: usize) -> Option<Pages> {
        // All of it is about to be drawn; populating at once is faster than a fault per page.
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_POPULATE;
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        let ptr = unsafe { libc::mmap(null_mut(), len, prot, flags, -1, 0) };
        (ptr != libc::MAP_FAILED).then_some(Pages { ptr, len })
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr, self.len) };
    }
}

/// Pages of the last list drawn, for the next one: a list is drawn again at
/// every step through it.
static mut SPARE: Option<Pages> = None;

/// The window list or menu was closed: give its memory back.
pub fn list_closed() {
    unsafe { SPARE = None };
}

unsafe extern "C" fn buf_destroy(b: *mut wlr_buffer) {
    unsafe {
        let me = Box::from_raw(b as *mut CairoBuffer);
        cairo_surface_destroy(me.surface);
        if me.pages.is_some() {
            SPARE = me.pages;
        }
    }
}

unsafe extern "C" fn buf_begin(
    b: *mut wlr_buffer,
    _flags: u32,
    data: *mut *mut c_void,
    format: *mut u32,
    stride: *mut usize,
) -> bool {
    unsafe {
        let me = b as *mut CairoBuffer;
        *data = cairo_image_surface_get_data((*me).surface) as *mut c_void;
        *format = DRM_FORMAT_ARGB8888;
        *stride = cairo_image_surface_get_stride((*me).surface) as usize;
    }
    true
}

unsafe extern "C" fn buf_end(_: *mut wlr_buffer) {}

static BUFFER_IMPL: wlr_buffer_impl = wlr_buffer_impl {
    destroy: Some(buf_destroy),
    get_dmabuf: None,
    get_shm: None,
    begin_data_ptr_access: Some(buf_begin),
    end_data_ptr_access: Some(buf_end),
};

/// Everything the look of a title bar depends on.
#[derive(Clone, PartialEq)]
pub struct TitleState {
    pub title: String,
    pub width: i32,
    pub scale: f64,
    pub active: bool,
    pub maximized: bool,
    pub hover: Option<Button>,
}

/// The title as drawn. The buffer covers the text only.
struct Text {
    /// Where the buffer starts, from the left end of the room for the text, or
    /// from the right end if the text is right-aligned.
    offset: i32,
    right: bool,
    /// Room the text needs, or `None` if it was cut to fit.
    needs: Option<i32>,
}

/// The scene nodes of a title bar.
pub struct TitleBar {
    pub tree: *mut wlr_scene_tree,
    background: *mut wlr_scene_rect,
    text: *mut wlr_scene_buffer,
    buttons: *mut wlr_scene_buffer,
    drawn: Option<TitleState>,
    drawn_text: Option<Text>,
}

fn text_color(bg: [f32; 4]) -> [f64; 3] {
    let lum = 0.299 * bg[0] + 0.587 * bg[1] + 0.114 * bg[2];
    if lum > 0.6 { [0.0, 0.0, 0.0] } else { [1.0, 1.0, 1.0] }
}

/// The buttons that fit on a bar `width` wide.
fn button_count(width: i32) -> i32 {
    (width / BUTTON_W).clamp(0, 3)
}

/// Room for the text on a bar `width` wide, starting at `TEXT_X`.
fn text_room(width: i32) -> i32 {
    (width - 3 * BUTTON_W - 2 * TEXT_X).max(0)
}

impl TitleBar {
    pub fn new(parent: *mut wlr_scene_tree) -> TitleBar {
        unsafe {
            let tree = wlr_scene_tree_create(parent);
            TitleBar {
                tree,
                background: wlr_scene_rect_create(tree, 0, 0, INACTIVE_BG.as_ptr()),
                text: wlr_scene_buffer_create(tree, null_mut()),
                buttons: wlr_scene_buffer_create(tree, null_mut()),
                drawn: None,
                drawn_text: None,
            }
        }
    }

    /// Bring the title bar to `st`, drawing only the parts that look different.
    pub fn update(&mut self, st: TitleState, font: &str, active_color: [f32; 4]) {
        if self.drawn.as_ref() == Some(&st) {
            return;
        }
        let _t = perf::span("deco.render");
        let old = self.drawn.take();
        let bg = if st.active { active_color } else { INACTIVE_BG };
        let fg = if st.active { text_color(bg) } else { INACTIVE_FG };
        let same_look = |o: &TitleState| o.scale == st.scale && o.active == st.active;
        let old = old.as_ref().filter(|o| same_look(o));
        unsafe {
            wlr_scene_rect_set_size(self.background, st.width, TITLE_H);
            if old.is_none() {
                wlr_scene_rect_set_color(self.background, [bg[0], bg[1], bg[2], 1.0].as_ptr());
            }

            let n = button_count(st.width);
            let same =
                |o: &TitleState| o.maximized == st.maximized && o.hover == st.hover && button_count(o.width) == n;
            if !old.is_some_and(same) {
                let buf = if n > 0 { render_buttons(&st, n, fg) } else { null_mut() };
                show(self.buttons, buf, n * BUTTON_W);
            }
            wlr_scene_node_set_position(&mut (*self.buttons).node, st.width - n * BUTTON_W, 0);

            let room = text_room(st.width);
            let fits = |t: &Text, o: &TitleState| room == text_room(o.width) || t.needs.is_some_and(|w| w <= room);
            let same = |o: &TitleState| o.title == st.title && self.drawn_text.as_ref().is_some_and(|t| fits(t, o));
            if !old.is_some_and(same) {
                let drawn =
                    (room > 0 && !st.title.is_empty()).then(|| render_text(&st.title, font, st.scale, room, fg));
                let (buf, width) = drawn.as_ref().map_or((null_mut(), 0), |d| (d.1, d.2));
                show(self.text, buf, width);
                self.drawn_text = drawn.map(|d| d.0);
            }
            if let Some(t) = &self.drawn_text {
                let x = TEXT_X + t.offset + if t.right { room } else { 0 };
                wlr_scene_node_set_position(&mut (*self.text).node, x, 0);
            }
        }
        self.drawn = Some(st);
    }
}

/// Give `node` a buffer of ours, `width` by `TITLE_H`, or none (null).
unsafe fn show(node: *mut wlr_scene_buffer, buf: *mut wlr_buffer, width: i32) {
    unsafe {
        wlr_scene_buffer_set_buffer(node, buf);
        if !buf.is_null() {
            wlr_buffer_drop(buf);
            wlr_scene_buffer_set_dest_size(node, width, TITLE_H);
        }
    }
}

/// The `n` rightmost buttons, on a transparent background.
unsafe fn render_buttons(st: &TitleState, n: i32, fg: [f64; 3]) -> *mut wlr_buffer {
    let (wf, hf, bw) = ((n * BUTTON_W) as f64, TITLE_H as f64, BUTTON_W as f64);
    let (pw, ph) = ((wf * st.scale).ceil() as i32, (hf * st.scale).ceil() as i32);
    unsafe {
        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph);
        let cr = cairo_create(surface);
        cairo_scale(cr, st.scale, st.scale);
        // Right to left.
        let buttons = [Button::Close, Button::Maximize, Button::Minimize];
        for (i, b) in buttons.iter().take(n as usize).enumerate() {
            let x0 = wf - bw * (i as f64 + 1.0);
            let mut glyph = fg;
            if st.hover == Some(*b) {
                if *b == Button::Close {
                    cairo_set_source_rgba(cr, CLOSE_HOVER[0], CLOSE_HOVER[1], CLOSE_HOVER[2], 1.0);
                    glyph = [1.0, 1.0, 1.0];
                } else {
                    let v = if fg[0] > 0.5 { 1.0 } else { 0.0 };
                    cairo_set_source_rgba(cr, v, v, v, 0.18);
                }
                cairo_rectangle(cr, x0, 0.0, bw, hf);
                cairo_fill(cr);
            }
            cairo_set_source_rgba(cr, glyph[0], glyph[1], glyph[2], 1.0);
            cairo_set_line_width(cr, 1.0);
            let (cx, cy) = ((x0 + bw / 2.0).floor() + 0.5, (hf / 2.0).floor() + 0.5);
            match b {
                Button::Close => {
                    cairo_move_to(cr, cx - 5.0, cy - 5.0);
                    cairo_line_to(cr, cx + 5.0, cy + 5.0);
                    cairo_move_to(cr, cx + 5.0, cy - 5.0);
                    cairo_line_to(cr, cx - 5.0, cy + 5.0);
                }
                Button::Maximize if st.maximized => {
                    cairo_rectangle(cr, cx - 5.0, cy - 3.0, 8.0, 8.0);
                    cairo_move_to(cr, cx - 3.0, cy - 3.0);
                    cairo_line_to(cr, cx - 3.0, cy - 5.0);
                    cairo_line_to(cr, cx + 5.0, cy - 5.0);
                    cairo_line_to(cr, cx + 5.0, cy + 3.0);
                    cairo_line_to(cr, cx + 3.0, cy + 3.0);
                }
                Button::Maximize => cairo_rectangle(cr, cx - 5.0, cy - 5.0, 10.0, 10.0),
                Button::Minimize => {
                    cairo_move_to(cr, cx - 5.0, cy);
                    cairo_line_to(cr, cx + 5.0, cy);
                }
            }
            cairo_stroke(cr);
        }

        cairo_destroy(cr);
        into_buffer(surface, pw, ph, None)
    }
}

/// The title in a bar with `room` for it, on a transparent background. Returns
/// the buffer and its width too.
unsafe fn render_text(text: &str, font: &str, scale: f64, room: i32, fg: [f64; 3]) -> (Text, *mut wlr_buffer, i32) {
    /// Glyphs may reach a little outside of the text's logical box.
    const PAD: i32 = 4;
    unsafe {
        // Pango measures for a cairo context, before the size of the surface is known.
        let probe = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 0, 0);
        let cr = cairo_create(probe);
        cairo_scale(cr, scale, scale);
        let (layout, logical) = layout_text(cr, text, font, room);
        cairo_destroy(cr);
        cairo_surface_destroy(probe);

        let from = logical.x - PAD;
        // A multiple of 4 is a whole number of pixels at every quarter scale.
        let width = (logical.width + 2 * PAD + 3) / 4 * 4;
        let (pw, ph) = (
            (width as f64 * scale).ceil() as i32,
            (TITLE_H as f64 * scale).ceil() as i32,
        );
        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph);
        let cr = cairo_create(surface);
        cairo_scale(cr, scale, scale);
        show_text(cr, layout, &logical, -from, 0, fg);
        let cut = pango_layout_is_ellipsized(layout) != 0;
        g_object_unref(layout);
        cairo_destroy(cr);

        let right = pango_find_base_dir(text.as_ptr() as *const c_char, text.len() as c_int) == PANGO_DIRECTION_RTL;
        let text = Text {
            offset: if right { from - room } else { from },
            right,
            needs: (!cut).then_some(logical.width),
        };
        (text, into_buffer(surface, pw, ph, None), width)
    }
}

/// Lay out one line of text in `width`. Pango picks the direction from the
/// text, so Arabic aligns right. The caller owns the layout.
unsafe fn layout_text(cr: *mut cairo_t, text: &str, font: &str, width: i32) -> (*mut c_void, PangoRectangle) {
    unsafe {
        let layout = pango_cairo_create_layout(cr);
        let desc = CString::new(format!("{font} 10")).unwrap_or_default();
        let fd = pango_font_description_from_string(desc.as_ptr());
        pango_layout_set_font_description(layout, fd);
        pango_font_description_free(fd);
        pango_layout_set_single_paragraph_mode(layout, 1);
        pango_layout_set_ellipsize(layout, PANGO_ELLIPSIZE_END);
        pango_layout_set_width(layout, width * PANGO_SCALE);
        pango_layout_set_text(layout, text.as_ptr() as *const c_char, text.len() as c_int);
        let mut logical = PangoRectangle::default();
        pango_layout_get_pixel_extents(layout, null_mut(), &mut logical);
        (layout, logical)
    }
}

/// Draw a layout whose left edge is at `x` in the `TITLE_H` high row at `y`.
unsafe fn show_text(cr: *mut cairo_t, layout: *mut c_void, logical: &PangoRectangle, x: i32, y: i32, color: [f64; 3]) {
    unsafe {
        cairo_set_source_rgba(cr, color[0], color[1], color[2], 1.0);
        cairo_move_to(cr, x as f64, (y + (TITLE_H - logical.height) / 2) as f64);
        pango_cairo_show_layout(cr, layout);
    }
}

unsafe fn into_buffer(surface: *mut cairo_surface_t, pw: i32, ph: i32, pages: Option<Pages>) -> *mut wlr_buffer {
    unsafe {
        cairo_surface_flush(surface);
        let b = Box::into_raw(Box::new(CairoBuffer {
            base: std::mem::zeroed(),
            surface,
            pages,
        }));
        wlr_buffer_init(&mut (*b).base, &BUFFER_IMPL, pw, ph);
        &mut (*b).base
    }
}

/// A surface with the given pixels, 4 bytes each and without padding.
unsafe fn surface_from(width: i32, height: i32, pixels: &[u8]) -> *mut cairo_surface_t {
    unsafe {
        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, width, height);
        let stride = cairo_image_surface_get_stride(surface) as usize;
        let data = cairo_image_surface_get_data(surface);
        for (i, row) in pixels
            .chunks_exact(width as usize * 4)
            .take(height as usize)
            .enumerate()
        {
            std::ptr::copy_nonoverlapping(row.as_ptr(), data.add(i * stride), row.len());
        }
        cairo_surface_mark_dirty(surface);
        surface
    }
}

/// A buffer with the given pixels. The caller owns it as with `render_list`.
pub fn image_buffer(width: i32, height: i32, pixels: &[u8]) -> *mut wlr_buffer {
    unsafe { into_buffer(surface_from(width, height, pixels), width, height, None) }
}

/// An application icon, drawn at the pixel size it is shown at.
pub struct Icon(*mut cairo_surface_t);

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { cairo_surface_destroy(self.0) };
    }
}

impl Icon {
    /// An icon of `px` by `px` pixels.
    pub fn from_pixels(px: i32, pixels: &[u8]) -> Icon {
        Icon(unsafe { surface_from(px, px, pixels) })
    }

    /// Load a PNG file, fitted into a square of `px` pixels.
    pub fn load_png(path: &Path, px: i32) -> Option<Icon> {
        let _t = perf::span("icon.load");
        let file = CString::new(path.to_str()?).ok()?;
        let size = px as f64;
        unsafe {
            let icon = Icon(cairo_image_surface_create(CAIRO_FORMAT_ARGB32, px, px));
            let cr = cairo_create(icon.0);
            let png = cairo_image_surface_create_from_png(file.as_ptr());
            // A file that cannot be read gives a surface of size 0.
            let (w, h) = (
                cairo_image_surface_get_width(png) as f64,
                cairo_image_surface_get_height(png) as f64,
            );
            let ok = w > 0.0 && h > 0.0;
            if ok {
                let k = size / w.max(h);
                cairo_scale(cr, k, k);
                cairo_set_source_surface(cr, png, (size / k - w) / 2.0, (size / k - h) / 2.0);
                cairo_paint(cr);
            }
            cairo_surface_destroy(png);
            cairo_destroy(cr);
            ok.then_some(icon)
        }
    }
}

/// librsvg, loaded by hand: it and the libraries it needs take megabytes, so
/// only the short-lived process that draws SVG icons has them.
pub struct Svg {
    new_from_file: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
    render_document: unsafe extern "C" fn(*mut c_void, *mut cairo_t, *const RsvgRectangle, *mut *mut c_void) -> c_int,
}

impl Svg {
    pub fn open() -> Option<Svg> {
        unsafe {
            let lib = libc::dlopen(c"librsvg-2.so.2".as_ptr(), libc::RTLD_NOW);
            if lib.is_null() {
                return None;
            }
            let symbol = |name: &std::ffi::CStr| Some(libc::dlsym(lib, name.as_ptr())).filter(|p| !p.is_null());
            Some(Svg {
                new_from_file: std::mem::transmute::<*mut c_void, _>(symbol(c"rsvg_handle_new_from_file")?),
                render_document: std::mem::transmute::<*mut c_void, _>(symbol(c"rsvg_handle_render_document")?),
            })
        }
    }

    /// The pixels of an SVG file fitted into a square of `px` pixels.
    pub fn render(&self, path: &Path, px: i32) -> Option<Vec<u8>> {
        let file = CString::new(path.to_str()?).ok()?;
        let viewport = RsvgRectangle {
            x: 0.0,
            y: 0.0,
            width: px as f64,
            height: px as f64,
        };
        unsafe {
            let svg = (self.new_from_file)(file.as_ptr(), null_mut());
            if svg.is_null() {
                return None;
            }
            let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, px, px);
            let cr = cairo_create(surface);
            let ok = (self.render_document)(svg, cr, &viewport, null_mut()) != 0;
            cairo_destroy(cr);
            g_object_unref(svg);
            cairo_surface_flush(surface);
            let row = px as usize * 4;
            let stride = cairo_image_surface_get_stride(surface) as usize;
            let data = std::slice::from_raw_parts(cairo_image_surface_get_data(surface), stride * px as usize);
            let pixels = data.chunks_exact(stride).flat_map(|r| &r[..row]).copied().collect();
            cairo_surface_destroy(surface);
            ok.then_some(pixels)
        }
    }
}

/// A line of the window list or the window menu.
pub struct Row {
    pub icon: Option<Rc<Icon>>,
    pub text: String,
    pub selected: bool,
    pub dim: bool,
}

/// Draw the window list or the window menu, `TITLE_H` per row, with a column for icons
/// if `icons`. Returns a buffer the caller hands to the scene and then drops.
pub fn render_list(
    rows: &[Row],
    width: i32,
    scale: f64,
    font: &str,
    active_color: [f32; 4],
    icons: bool,
) -> *mut wlr_buffer {
    let (pw, ph) = (
        (width as f64 * scale).ceil() as i32,
        ((rows.len() as i32 * TITLE_H) as f64 * scale).ceil() as i32,
    );
    unsafe {
        let len = pw as usize * 4 * ph as usize;
        #[allow(static_mut_refs)]
        let pages = SPARE.take().filter(|p| p.len == len).or_else(|| Pages::new(len));
        let surface = match &pages {
            Some(p) => cairo_image_surface_create_for_data(p.ptr as *mut u8, CAIRO_FORMAT_ARGB32, pw, ph, pw * 4),
            None => cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph),
        };
        let cr = cairo_create(surface);
        cairo_scale(cr, scale, scale);
        let bg = INACTIVE_BG;
        cairo_set_source_rgba(cr, bg[0] as f64, bg[1] as f64, bg[2] as f64, 1.0);
        cairo_paint(cr);
        for (i, row) in rows.iter().enumerate() {
            let y = i as i32 * TITLE_H;
            let fg = if row.selected {
                let c = active_color;
                cairo_set_source_rgba(cr, c[0] as f64, c[1] as f64, c[2] as f64, 1.0);
                cairo_rectangle(cr, 0.0, y as f64, width as f64, TITLE_H as f64);
                cairo_fill(cr);
                text_color(c)
            } else if row.dim {
                DIM_FG
            } else {
                INACTIVE_FG
            };
            let pad = (TITLE_H - ICON) / 2;
            if let Some(icon) = &row.icon {
                let device = |v: i32| (v as f64 * scale).round();
                cairo_save(cr);
                cairo_identity_matrix(cr);
                cairo_set_source_surface(cr, icon.0, device(10), device(y + pad));
                cairo_paint_with_alpha(cr, if row.dim && !row.selected { 0.5 } else { 1.0 });
                cairo_restore(cr);
            }
            // Titles line up whether or not a row has an icon.
            let x = if icons { 10 + ICON + 8 } else { 10 };
            if width > x + 10 && !row.text.is_empty() {
                let (layout, logical) = layout_text(cr, &row.text, font, width - x - 10);
                show_text(cr, layout, &logical, x, y, fg);
                g_object_unref(layout);
            }
        }
        cairo_destroy(cr);
        into_buffer(surface, pw, ph, pages)
    }
}

/// Which button is at `x` (relative to the title bar's left edge) on a bar `width` wide.
pub fn button_at(x: i32, width: i32) -> Option<Button> {
    let from_right = width - x;
    if from_right <= 0 {
        return None;
    }
    match (from_right - 1) / BUTTON_W {
        0 => Some(Button::Close),
        1 => Some(Button::Maximize),
        2 => Some(Button::Minimize),
        _ => None,
    }
}
