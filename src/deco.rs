//! Server-side title bars and the window list, drawn with cairo and Pango (so titles in Arabic,
//! Japanese, ... are shaped and laid out right-to-left where needed) into a
//! `wlr_buffer` that the scene shows.

use crate::ffi::*;
use crate::perf;
use std::ffi::{CString, c_char, c_int, c_void};

pub const TITLE_H: i32 = 28;
pub const BORDER: i32 = 1;
pub const BUTTON_W: i32 = 44;
pub const INACTIVE_BG: [f32; 4] = [0.93, 0.93, 0.93, 1.0];
pub const INACTIVE_FG: [f64; 3] = [0.45, 0.45, 0.45];
/// Minimized windows in the window list.
const DIM_FG: [f64; 3] = [0.68, 0.68, 0.68];
pub const INACTIVE_BORDER: [f32; 4] = [0.65, 0.65, 0.65, 1.0];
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
            draw_text(cr, &st.title, font, 0, text_w, fg);
        }

        cairo_destroy(cr);
        into_buffer(surface, pw, ph)
    }
}

/// One line of text, starting 10 px from the left, in the `TITLE_H` high row at `y`.
/// Pango picks the direction from the text, so Arabic aligns right.
unsafe fn draw_text(cr: *mut cairo_t, text: &str, font: &str, y: i32, width: i32, color: [f64; 3]) {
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
        cairo_move_to(cr, 10.0, (y + (TITLE_H - th) / 2) as f64);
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

/// A line of the window list.
pub struct Row {
    pub text: String,
    pub selected: bool,
    pub dim: bool,
}

/// Draw the window list, `TITLE_H` per row. The caller owns the buffer as with `render`.
pub fn render_list(rows: &[Row], width: i32, scale: f64, font: &str, active_color: [f32; 4]) -> *mut wlr_buffer {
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
            if width > 20 && !row.text.is_empty() {
                draw_text(cr, &row.text, font, y, width - 20, fg);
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
