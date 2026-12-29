//! Cursor images from the xcursor theme. `wlr_xcursor_manager` reads every
//! cursor of a theme at once, which takes megabytes at larger scales. Here a
//! cursor is read when it is first shown, into a manager whose themes we fill
//! ourselves; choosing the image for each output and playing animated cursors
//! stay with `wlr_cursor`.

use crate::deco;
use crate::ffi::*;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Where wlroots looks when neither `XCURSOR_PATH` nor `XDG_DATA_HOME` says otherwise.
const DATA_HOME: &str = "~/.local/share";
const PATH: &str = "~/.icons:/usr/share/icons:/usr/share/pixmaps:~/.cursors:/usr/share/cursors/xorg-x11";
const MAX_SIZE: u32 = 0x7fff;

/// One size of the theme, with the cursors read so far.
struct Scaled {
    theme: *mut wlr_xcursor_theme,
    cursors: Vec<*mut wlr_xcursor>,
}

pub struct Theme {
    name: String,
    size: u32,
    dirs: Vec<PathBuf>,
    /// Never destroyed: wlroots would free what we allocated.
    manager: *mut wlr_xcursor_manager,
    scaled: Vec<Scaled>,
    /// The cursor last asked for.
    shown: CString,
}

struct Image {
    width: u32,
    height: u32,
    hotspot: (u32, u32),
    delay: u32,
    pixels: Vec<u8>,
}

impl Theme {
    pub fn new() -> Theme {
        let var = |name| std::env::var(name).ok();
        let name = var("XCURSOR_THEME").unwrap_or_else(|| "default".into());
        let size = var("XCURSOR_SIZE").and_then(|s| s.parse().ok()).unwrap_or(24);
        let path = var("XCURSOR_PATH").unwrap_or_else(|| {
            let data = var("XDG_DATA_HOME").filter(|d| d.starts_with('/'));
            format!("{}/icons:{PATH}", data.as_deref().unwrap_or(DATA_HOME))
        });
        let c_name = CString::new(name.as_str()).unwrap_or_default();
        Theme {
            dirs: search_path(&path, var("HOME").as_deref()),
            manager: unsafe { wlr_xcursor_manager_create(c_name.as_ptr(), size) },
            name,
            size,
            scaled: Vec::new(),
            shown: c"default".into(),
        }
    }

    /// Get ready for an output of this scale. Must come before `wlr_cursor`
    /// learns of the scale; otherwise wlroots reads the whole theme for it.
    pub fn add_scale(&mut self, scale: f32) {
        if self.has(scale) {
            return;
        }
        let size = (self.size as f32 * scale) as i32;
        let mut s = Scaled {
            theme: Box::into_raw(Box::new(wlr_xcursor_theme {
                size,
                ..Default::default()
            })),
            cursors: Vec::new(),
        };
        // Without a default cursor there is no usable theme: wlroots brings its own.
        if !self.read(&mut s, c"default") {
            return;
        }
        self.read(&mut s, &self.shown);
        let entry = Box::into_raw(Box::new(wlr_xcursor_manager_theme {
            scale,
            theme: s.theme,
            ..Default::default()
        }));
        unsafe { wl_list_insert(&mut (*self.manager).scaled_themes, &mut (*entry).link) };
        self.scaled.push(s);
    }

    /// Show the cursor called `name`.
    pub fn show(&mut self, cursor: *mut wlr_cursor, name: &CStr) {
        if *self.shown != *name {
            self.shown = name.into();
            let mut scaled = std::mem::take(&mut self.scaled);
            for s in &mut scaled {
                self.read(s, name);
            }
            self.scaled = scaled;
        }
        unsafe { wlr_cursor_set_xcursor(cursor, self.manager, name.as_ptr()) };
    }

    fn has(&self, scale: f32) -> bool {
        let off = std::mem::offset_of!(wlr_xcursor_manager_theme, link);
        unsafe {
            crate::listener::list_iter::<wlr_xcursor_manager_theme>(&mut (*self.manager).scaled_themes, off)
                .any(|t| (*t).scale == scale)
        }
    }

    /// Have the cursor `name` in `s`, under its own or its legacy name; `wlr_cursor`
    /// looks for both. Returns whether the theme has it.
    fn read(&self, s: &mut Scaled, name: &CStr) -> bool {
        let Ok(name) = name.to_str() else { return false };
        for n in [Some(name), legacy_name(name)].into_iter().flatten() {
            let known = |&c: &*mut wlr_xcursor| unsafe { CStr::from_ptr((*c).name) }.to_bytes() == n.as_bytes();
            if s.cursors.iter().any(known) {
                return true;
            }
            let size = unsafe { (*s.theme).size } as u32;
            if let Some(images) = find(&self.dirs, &self.name, n, size, &mut Vec::new()) {
                s.cursors.push(new_cursor(n, images));
                unsafe {
                    (*s.theme).cursors = s.cursors.as_mut_ptr();
                    (*s.theme).cursor_count = s.cursors.len() as u32;
                }
                return true;
            }
        }
        false
    }
}

fn new_cursor(name: &str, images: Vec<Image>) -> *mut wlr_xcursor {
    let total_delay = images.iter().map(|i| i.delay).sum();
    let images: Vec<_> = images
        .into_iter()
        .map(|i| {
            let buffer = deco::image_buffer(i.width as i32, i.height as i32, &i.pixels);
            let mut image = wlr_xcursor_image {
                width: i.width,
                height: i.height,
                hotspot_x: i.hotspot.0,
                hotspot_y: i.hotspot.1,
                delay: i.delay,
                ..Default::default()
            };
            // `wlr_xcursor_image_get_buffer` returns the `wlr_buffer` this starts with,
            // and that is all wlroots does with it before the theme is destroyed.
            image.WLR_PRIVATE.readonly_buffer = buffer as *mut _;
            Box::into_raw(Box::new(image))
        })
        .collect();
    let images = Box::leak(images.into_boxed_slice());
    Box::into_raw(Box::new(wlr_xcursor {
        image_count: images.len() as u32,
        images: images.as_mut_ptr(),
        name: CString::new(name).unwrap_or_default().into_raw(),
        total_delay,
    }))
}

fn search_path(path: &str, home: Option<&str>) -> Vec<PathBuf> {
    path.split(':')
        .filter_map(|p| match p.strip_prefix('~') {
            Some(rest) => Some(Path::new(home?).join(rest.trim_start_matches('/'))),
            None => Some(p.into()),
        })
        .collect()
}

/// The names wlroots falls back to for themes made before the CSS names.
fn legacy_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "default" => "left_ptr",
        "text" => "xterm",
        "pointer" => "hand1",
        "wait" => "watch",
        "all-scroll" => "grabbing",
        "sw-resize" => "bottom_left_corner",
        "se-resize" => "bottom_right_corner",
        "s-resize" => "bottom_side",
        "w-resize" => "left_side",
        "e-resize" => "right_side",
        "nw-resize" => "top_left_corner",
        "ne-resize" => "top_right_corner",
        "n-resize" => "top_side",
        _ => return None,
    })
}

/// The images of the cursor `name` in `theme` or the themes it inherits from.
fn find(dirs: &[PathBuf], theme: &str, name: &str, size: u32, visited: &mut Vec<String>) -> Option<Vec<Image>> {
    if visited.iter().any(|v| v == theme) {
        return None;
    }
    visited.push(theme.into());
    let load = |d: &PathBuf| load(&d.join(theme).join("cursors").join(name), size);
    if let Some(images) = dirs.iter().find_map(load) {
        return Some(images);
    }
    let index = |d: &PathBuf| inherits(&std::fs::read_to_string(d.join(theme).join("index.theme")).ok()?);
    let parents = dirs.iter().find_map(index)?;
    parents.iter().find_map(|p| find(dirs, p, name, size, visited))
}

fn inherits(index: &str) -> Option<Vec<String>> {
    let value = |l: &str| Some(l.strip_prefix("Inherits")?.trim_start().strip_prefix('=')?.to_string());
    let list = index.lines().find_map(value)?;
    let names = list.split([';', ',', ' ', '\t']).filter(|n| !n.is_empty());
    Some(names.map(Into::into).collect())
}

/// Read the images of an Xcursor file whose nominal size is closest to `size`.
fn load(path: &Path, size: u32) -> Option<Vec<Image>> {
    const IMAGE: u32 = 0xfffd_0002;
    let file = File::open(path).ok()?;
    let words = |at: u32, n: usize| -> Option<Vec<u32>> {
        let mut b = vec![0; n * 4];
        file.read_exact_at(&mut b, at as u64).ok()?;
        Some(
            b.chunks_exact(4)
                .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
                .collect(),
        )
    };
    let head = words(0, 4)?;
    let (magic, header, count) = (head[0], head[1], head[3]);
    if magic != u32::from_le_bytes(*b"Xcur") || count > 0x10000 {
        return None;
    }
    // Type, nominal size and position of each chunk.
    let toc = words(header, count as usize * 3)?;
    let chunks = || toc.chunks_exact(3).filter(|c| c[0] == IMAGE);
    let best = chunks().map(|c| c[1]).min_by_key(|s| s.abs_diff(size))?;
    chunks()
        .filter(|c| c[1] == best)
        .map(|c| {
            let h = words(c[2], 9)?;
            let (width, height, hotspot) = (h[4], h[5], (h[6], h[7]));
            let sizes = 1..=MAX_SIZE;
            if h[1..3] != c[..2] || !sizes.contains(&width) || !sizes.contains(&height) {
                return None;
            }
            if hotspot.0 > width || hotspot.1 > height {
                return None;
            }
            let mut pixels = vec![0; width as usize * height as usize * 4];
            file.read_exact_at(&mut pixels, c[2] as u64 + 36).ok()?;
            Some(Image {
                width,
                height,
                hotspot,
                delay: h[8],
                pixels,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Xcursor file with images of 1x1 pixel: nominal size, delay and pixel of each.
    fn file(images: &[(u32, u32, u32)]) -> Vec<u8> {
        let n = images.len() as u32;
        let mut w = vec![u32::from_le_bytes(*b"Xcur"), 16, 0x10000, n];
        for (i, (size, ..)) in images.iter().enumerate() {
            w.extend([0xfffd_0002, *size, 16 + n * 12 + i as u32 * 40]);
        }
        for (size, delay, pixel) in images {
            w.extend([36, 0xfffd_0002, *size, 1, 1, 1, 0, 1, *delay, *pixel]);
        }
        w.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(test: &str) -> Dir {
            Dir(std::env::temp_dir().join(format!("rgw-cursor-{test}-{}", std::process::id())))
        }

        fn write(&self, path: &str, data: &[u8]) {
            let p = self.0.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        }

        fn pixel(&self, theme: &str, name: &str) -> Option<u8> {
            let images = find(&[self.0.clone()], theme, name, 24, &mut Vec::new())?;
            Some(images[0].pixels[0])
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn all_frames_of_the_closest_size_are_read() {
        let d = Dir::new("size");
        d.write("c", &file(&[(24, 0, 1), (48, 10, 2), (48, 20, 3), (96, 0, 4)]));
        let frames = |size| -> Vec<(u32, u8)> {
            let images = load(&d.0.join("c"), size).unwrap();
            images.iter().map(|i| (i.delay, i.pixels[0])).collect()
        };
        assert_eq!(frames(36 - 1), [(0, 1)]);
        assert_eq!(frames(40), [(10, 2), (20, 3)]);
        assert_eq!(frames(500), [(0, 4)]);
    }

    #[test]
    fn damaged_files_are_refused() {
        let d = Dir::new("damaged");
        let good = file(&[(24, 0, 1), (24, 0, 2)]);
        for len in [0, 10, 30, good.len() - 1] {
            d.write("c", &good[..len]);
            assert!(load(&d.0.join("c"), 24).is_none());
        }
        d.write("c", b"not a cursor, but long enough to hold a header");
        assert!(load(&d.0.join("c"), 24).is_none());
    }

    #[test]
    fn a_theme_comes_before_the_ones_it_inherits_from() {
        let d = Dir::new("inherit");
        d.write("a/index.theme", b"[Icon Theme]\nInherits = b, c\n");
        d.write("b/index.theme", b"[Icon Theme]\nInherits=a\n");
        d.write("a/cursors/default", &file(&[(24, 0, 1)]));
        d.write("b/cursors/default", &file(&[(24, 0, 2)]));
        d.write("b/cursors/text", &file(&[(24, 0, 3)]));
        d.write("c/cursors/wait", &file(&[(24, 0, 4)]));
        assert_eq!(d.pixel("a", "default"), Some(1));
        assert_eq!(d.pixel("a", "text"), Some(3));
        assert_eq!(d.pixel("a", "wait"), Some(4));
        assert_eq!(d.pixel("a", "grab"), None);
    }

    #[test]
    fn home_is_expanded_in_the_search_path() {
        let dirs = search_path("~/.icons:/usr/share/icons", Some("/home/u"));
        assert_eq!(dirs, [Path::new("/home/u/.icons"), Path::new("/usr/share/icons")]);
        assert_eq!(search_path("~/.icons:/x", None), [Path::new("/x")]);
    }
}
