//! Server-side title bars, the window list and the window menu, drawn with cairo and Pango (so titles in Arabic,
//! Japanese, ... are shaped and laid out right-to-left where needed) into a
//! `wlr_buffer` that the scene shows.

use crate::ffi::*;
use crate::perf;
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::null_mut;
use std::rc::Rc;

pub const TITLE_H: i32 = 28;
pub const BORDER: i32 = 1;
pub const BUTTON_W: i32 = 44;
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
    fn cairo_image_surface_get_data(s: *mut cairo_surface_t) -> *mut u8;
    fn cairo_image_surface_get_stride(s: *mut cairo_surface_t) -> c_int;
    fn cairo_surface_flush(s: *mut cairo_surface_t);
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

#[link(name = "rsvg-2")]
unsafe extern "C" {
    fn rsvg_handle_new_from_file(path: *const c_char, error: *mut *mut c_void) -> *mut c_void;
    fn rsvg_handle_render_document(
        h: *mut c_void,
        cr: *mut cairo_t,
        viewport: *const RsvgRectangle,
        error: *mut *mut c_void,
    ) -> c_int;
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
    fn pango_layout_get_pixel_size(l: *mut c_void, w: *mut c_int, h: *mut c_int);
    fn g_object_unref(o: *mut c_void);
}

const CAIRO_FORMAT_ARGB32: c_int = 0;
const PANGO_SCALE: c_int = 1024;
const PANGO_ELLIPSIZE_END: c_int = 3;
const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;

/// A `wlr_buffer` backed by a cairo image surface.
#[repr(C)]
struct CairoBuffer {
    base: wlr_buffer,
    surface: *mut cairo_surface_t,
}

unsafe extern "C" fn buf_destroy(b: *mut wlr_buffer) {
    unsafe {
        let me = Box::from_raw(b as *mut CairoBuffer);
        cairo_surface_destroy(me.surface);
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

/// Everything a title bar's pixels depend on.
#[derive(Clone, PartialEq)]
pub struct TitleState {
    pub title: String,
    pub width: i32,
    pub scale: f64,
    pub active: bool,
    pub maximized: bool,
    pub hover: Option<Button>,
}

fn text_color(bg: [f32; 4]) -> [f64; 3] {
    let lum = 0.299 * bg[0] + 0.587 * bg[1] + 0.114 * bg[2];
    if lum > 0.6 { [0.0, 0.0, 0.0] } else { [1.0, 1.0, 1.0] }
}

/// Draw a title bar. Returns a buffer the caller hands to the scene and then drops.
pub fn render(st: &TitleState, font: &str, active_color: [f32; 4]) -> *mut wlr_buffer {
    let _t = perf::span("deco.render");
    let w = st.width.max(1);
    let (pw, ph) = (
        (w as f64 * st.scale).ceil() as i32,
        (TITLE_H as f64 * st.scale).ceil() as i32,
    );
    let bg = if st.active { active_color } else { INACTIVE_BG };
    let fg = if st.active { text_color(bg) } else { INACTIVE_FG };
    let (wf, hf) = (w as f64, TITLE_H as f64);
    unsafe {
        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph);
        let cr = cairo_create(surface);
        cairo_scale(cr, st.scale, st.scale);
        cairo_set_source_rgba(cr, bg[0] as f64, bg[1] as f64, bg[2] as f64, 1.0);
        cairo_paint(cr);

        // Buttons, right to left: close, maximize, minimize.
        let buttons = [Button::Close, Button::Maximize, Button::Minimize];
        let bw = BUTTON_W as f64;
        for (i, b) in buttons.iter().enumerate() {
            let x0 = wf - bw * (i as f64 + 1.0);
            if x0 < 0.0 {
                break;
            }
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

        // Title.
        let text_w = (w - 3 * BUTTON_W - 20).max(0);
        if text_w > 0 && !st.title.is_empty() {
            draw_text(cr, &st.title, font, 10, 0, text_w, fg);
        }

        cairo_destroy(cr);
        into_buffer(surface, pw, ph)
    }
}

/// One line of text, starting at `x`, in the `TITLE_H` high row at `y`.
/// Pango picks the direction from the text, so Arabic aligns right.
unsafe fn draw_text(cr: *mut cairo_t, text: &str, font: &str, x: i32, y: i32, width: i32, color: [f64; 3]) {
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
        let (mut _tw, mut th) = (0, 0);
        pango_layout_get_pixel_size(layout, &mut _tw, &mut th);
        cairo_set_source_rgba(cr, color[0], color[1], color[2], 1.0);
        cairo_move_to(cr, x as f64, (y + (TITLE_H - th) / 2) as f64);
        pango_cairo_show_layout(cr, layout);
        g_object_unref(layout);
    }
}

unsafe fn into_buffer(surface: *mut cairo_surface_t, pw: i32, ph: i32) -> *mut wlr_buffer {
    unsafe {
        cairo_surface_flush(surface);
        let b = Box::into_raw(Box::new(CairoBuffer {
            base: std::mem::zeroed(),
            surface,
        }));
        wlr_buffer_init(&mut (*b).base, &BUFFER_IMPL, pw, ph);
        &mut (*b).base
    }
}

/// An application icon, drawn at the pixel size it is shown at.
pub struct Icon(*mut cairo_surface_t);

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { cairo_surface_destroy(self.0) };
    }
}

impl Icon {
    /// Load an SVG or PNG file, fitted into a square of `px` pixels.
    pub fn load(path: &Path, px: i32) -> Option<Icon> {
        let _t = perf::span("icon.load");
        let file = CString::new(path.to_str()?).ok()?;
        let size = px as f64;
        unsafe {
            let icon = Icon(cairo_image_surface_create(CAIRO_FORMAT_ARGB32, px, px));
            let cr = cairo_create(icon.0);
            let ok = if path.extension().is_some_and(|e| e == "svg") {
                let svg = rsvg_handle_new_from_file(file.as_ptr(), null_mut());
                let viewport = RsvgRectangle {
                    x: 0.0,
                    y: 0.0,
                    width: size,
                    height: size,
                };
                let ok = !svg.is_null() && rsvg_handle_render_document(svg, cr, &viewport, null_mut()) != 0;
                if !svg.is_null() {
                    g_object_unref(svg);
                }
                ok
            } else {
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
                ok
            };
            cairo_destroy(cr);
            ok.then_some(icon)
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
/// if `icons`. The caller owns the buffer as with `render`.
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
        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph);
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
                draw_text(cr, &row.text, font, x, y, width - x - 10, fg);
            }
        }
        cairo_destroy(cr);
        into_buffer(surface, pw, ph)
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
