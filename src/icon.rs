//! Application icons for the window list. The desktop file of an application
//! names an icon, which is looked up in the hicolor theme and in pixmaps.
//! Icons are drawn once and shared by the windows of an application.
//!
//! SVG files are drawn by a short-lived process, this program started with
//! `DRAW_SVG`, so that librsvg and its libraries do not stay in memory. The
//! list is shown without those icons until they arrive.

use crate::deco::{Icon, Svg};
use crate::ffi::*;
use crate::{perf, srv, switcher};
use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::ptr::null_mut;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

/// Icons kept; the least recently shown one goes first.
const MAX: usize = 128;
/// How long the directories are trusted not to have changed.
const RECHECK: Duration = Duration::from_secs(5);

/// First argument of the process that draws SVG files. The size in pixels and
/// the files follow. For each file it writes a byte to stdout, 1 if the pixels
/// come next and 0 if the file cannot be drawn.
pub const DRAW_SVG: &str = "--draw-svg";

/// App id and pixel size.
type Key = (String, i32);

/// A running process that draws icons.
struct Job {
    child: Child,
    stdout: ChildStdout,
    source: *mut wl_event_source,
    px: i32,
    keys: Vec<Key>,
    output: Vec<u8>,
}

pub struct Cache {
    /// Data directories, most preferred first.
    dirs: Vec<PathBuf>,
    /// Each with the `clock` of its last use. `None` is an application without an
    /// icon, or with one that is still being drawn.
    icons: HashMap<Key, (u64, Option<Rc<Icon>>)>,
    /// SVG files to draw.
    wanted: Vec<(Key, PathBuf)>,
    job: Option<Job>,
    clock: u64,
    /// Icon names by lowercased desktop file name and `StartupWMClass`, for app ids
    /// that no desktop file is named after. Read when the first such app id comes up.
    index: Option<HashMap<String, String>>,
    /// Modification times of the directories all of the above was read from.
    stamp: Vec<Option<SystemTime>>,
    checked: Option<Instant>,
}

impl Cache {
    pub fn new() -> Cache {
        let var = |name| std::env::var(name).ok().filter(|v: &String| !v.is_empty());
        let home = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|h| Path::new(&h).join(".local/share")));
        let system = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        Cache::of(home.into_iter().chain(system.split(':').map(PathBuf::from)).collect())
    }

    fn of(dirs: Vec<PathBuf>) -> Cache {
        Cache {
            dirs,
            icons: HashMap::new(),
            wanted: Vec::new(),
            job: None,
            clock: 0,
            index: None,
            stamp: Vec::new(),
            checked: None,
        }
    }

    /// The icon of the application whose windows have `app_id`, `px` pixels large.
    /// `None` if there is none, or none yet: `draw_wanted` gets the missing ones.
    pub fn get(&mut self, app_id: String, px: i32) -> Option<Rc<Icon>> {
        self.clock += 1;
        let key = (app_id, px);
        if let Some((used, icon)) = self.icons.get_mut(&key) {
            *used = self.clock;
            return icon.clone();
        }
        let _t = perf::span("icon.get");
        let icon = match self.find(&key.0, px) {
            Some(p) if p.extension().is_some_and(|e| e == "svg") => {
                self.wanted.push((key.clone(), p));
                None
            }
            Some(p) => Icon::load_png(&p, px).map(Rc::new),
            None => None,
        };
        if self.icons.len() >= MAX {
            let oldest = self.icons.iter().min_by_key(|(_, (used, _))| *used);
            if let Some(k) = oldest.map(|(k, _)| k.clone()) {
                self.icons.remove(&k);
            }
        }
        self.icons.insert(key, (self.clock, icon.clone()));
        icon
    }

    /// Start drawing the SVG icons asked for, unless that is already going on.
    pub fn draw_wanted(&mut self) {
        let Some(&((_, px), _)) = self.wanted.first() else {
            return;
        };
        if self.job.is_some() {
            return;
        }
        let _t = perf::span("icon.start");
        let (now, later) = std::mem::take(&mut self.wanted)
            .into_iter()
            .partition(|((_, p), _)| *p == px);
        self.wanted = later;
        let (keys, files): (Vec<Key>, Vec<PathBuf>) = Vec::into_iter(now).unzip();
        let child = Command::new("/proc/self/exe")
            .arg(DRAW_SVG)
            .arg(px.to_string())
            .args(files)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return eprintln!("radical-good-way: cannot draw icons: {e}"),
        };
        let Some(stdout) = child.stdout.take() else { return };
        let fd = stdout.as_raw_fd();
        let source = unsafe {
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
            wl_event_loop_add_fd(srv().event_loop, fd, WL_EVENT_READABLE, Some(job_readable), null_mut())
        };
        self.job = Some(Job {
            child,
            stdout,
            source,
            px,
            keys,
            output: Vec::new(),
        });
    }

    /// Read what the job wrote. Returns true once it is finished and its icons are here.
    fn read_job(&mut self) -> bool {
        let Some(job) = &mut self.job else { return false };
        if let Err(e) = job.stdout.read_to_end(&mut job.output)
            && e.kind() == ErrorKind::WouldBlock
        {
            return false;
        }
        let Some(mut job) = self.job.take() else { return false };
        unsafe { wl_event_source_remove(job.source) };
        let _ = job.child.wait();
        self.store(job.keys, job.px, &job.output);
        true
    }

    /// Keep the icons in the output of a job, unless they were forgotten meanwhile.
    fn store(&mut self, keys: Vec<Key>, px: i32, mut output: &[u8]) {
        let len = px as usize * px as usize * 4;
        for key in keys {
            let Some((&drawn, rest)) = output.split_first() else {
                return;
            };
            output = rest;
            if drawn == 0 {
                continue;
            }
            let Some((pixels, rest)) = output.split_at_checked(len) else {
                return;
            };
            output = rest;
            if let Some((_, icon)) = self.icons.get_mut(&key) {
                *icon = Some(Rc::new(Icon::from_pixels(px, pixels)));
            }
        }
    }

    /// Forget everything if applications or icons were installed or removed.
    /// The directories are looked at once in `RECHECK`.
    pub fn refresh(&mut self) {
        let now = Instant::now();
        if self.checked.is_none_or(|t| now.duration_since(t) >= RECHECK) {
            self.checked = Some(now);
            self.check();
        }
    }

    fn check(&mut self) {
        let subdirs = ["applications", "icons/hicolor", "pixmaps"];
        let modified = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let dirs = self.dirs.iter();
        let stamp: Vec<_> = dirs.flat_map(|d| subdirs.map(|s| modified(d.join(s)))).collect();
        if stamp != self.stamp {
            self.icons.clear();
            self.wanted.clear();
            self.index = None;
            self.stamp = stamp;
        }
    }

    /// The icon file to show `px` pixels large.
    fn find(&mut self, app_id: &str, px: i32) -> Option<PathBuf> {
        if app_id.is_empty() || app_id.contains('/') {
            return None;
        }
        let name = self.desktop_icon(app_id).unwrap_or_else(|| app_id.into());
        if name.starts_with('/') {
            return Some(PathBuf::from(name)).filter(|p| p.is_file());
        }
        let dirs = &self.dirs;
        dirs.iter()
            .find_map(|d| themed(&d.join("icons/hicolor"), &name, px))
            .or_else(|| {
                let pixmaps = dirs.iter().map(|d| d.join("pixmaps"));
                pixmaps
                    .flat_map(|d| ["svg", "png"].map(|ext| d.join(format!("{name}.{ext}"))))
                    .find(|p| p.is_file())
            })
    }

    /// `Icon` of the desktop file named after `app_id` or, failing that, of one that
    /// claims it with `StartupWMClass` or differs from it only in case.
    fn desktop_icon(&mut self, app_id: &str) -> Option<String> {
        let mut line = String::new();
        let named = |d: &PathBuf| d.join(format!("applications/{app_id}.desktop"));
        if let Some(e) = self.dirs.iter().find_map(|d| Entry::read(&named(d), &mut line)) {
            return e.icon;
        }
        let index = self.index.get_or_insert_with(|| index(&self.dirs));
        index.get(&app_id.to_ascii_lowercase()).cloned()
    }
}

unsafe extern "C" fn job_readable(_: i32, _: u32, _: *mut c_void) -> i32 {
    if srv().icons.read_job() {
        switcher::redraw();
        srv().icons.draw_wanted();
    }
    0
}

/// What the process started with `DRAW_SVG` does. `args` are the ones after it.
pub fn draw_svgs(mut args: impl Iterator<Item = OsString>, out: &mut impl Write) -> std::io::Result<()> {
    let px = args.next().and_then(|a| a.to_str()?.parse().ok()).unwrap_or(0);
    let svg = Svg::open();
    if svg.is_none() {
        eprintln!("radical-good-way: cannot load librsvg to draw icons");
    }
    for file in args {
        match svg.as_ref().and_then(|s| s.render(Path::new(&file), px)) {
            Some(pixels) => {
                out.write_all(&[1])?;
                out.write_all(&pixels)?;
            }
            None => out.write_all(&[0])?,
        }
    }
    out.flush()
}

fn index(dirs: &[PathBuf]) -> HashMap<String, String> {
    let _t = perf::span("icon.index");
    let mut index = HashMap::new();
    let mut line = String::new();
    let apps = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d.join("applications")).ok());
    for path in apps.flatten().flatten().map(|f| f.path()) {
        if path.extension().is_none_or(|e| e != "desktop") {
            continue;
        }
        let Some(Entry {
            icon: Some(icon),
            class,
        }) = Entry::read(&path, &mut line)
        else {
            continue;
        };
        let name = path.file_stem().and_then(|n| n.to_str());
        for key in name.into_iter().chain(class.as_deref()) {
            index.entry(key.to_ascii_lowercase()).or_insert_with(|| icon.clone());
        }
    }
    index
}

/// The keys of the `[Desktop Entry]` group of a desktop file that matter here.
struct Entry {
    icon: Option<String>,
    class: Option<String>,
}

impl Entry {
    /// `None` when the file cannot be opened. `line` is scratch space.
    fn read(path: &Path, line: &mut String) -> Option<Entry> {
        let mut file = BufReader::new(File::open(path).ok()?);
        let mut entry = Entry {
            icon: None,
            class: None,
        };
        let mut inside = false;
        loop {
            line.clear();
            if !file.read_line(line).is_ok_and(|n| n > 0) {
                break;
            }
            let l = line.trim();
            if l.starts_with('[') {
                if inside {
                    break;
                }
                inside = l == "[Desktop Entry]";
            } else if inside && let Some((key, value)) = l.split_once('=') {
                let value = Some(value.trim_start()).filter(|v| !v.is_empty());
                match key.trim_end() {
                    "Icon" => entry.icon = entry.icon.or(value.map(Into::into)),
                    "StartupWMClass" => entry.class = entry.class.or(value.map(Into::into)),
                    _ => {}
                }
            }
        }
        Some(entry)
    }
}

/// The scalable icon, else the smallest bitmap of at least `px`, else the largest one.
fn themed(theme: &Path, name: &str, px: i32) -> Option<PathBuf> {
    let svg = theme.join(format!("scalable/apps/{name}.svg"));
    if svg.is_file() {
        return Some(svg);
    }
    std::fs::read_dir(theme)
        .ok()?
        .flatten()
        .filter_map(|d| {
            let size: i32 = d.file_name().to_str()?.split_once('x')?.0.parse().ok()?;
            let png = d.path().join(format!("apps/{name}.png"));
            png.is_file().then_some((size, png))
        })
        .min_by_key(|(size, _)| if *size >= px { (0, *size) } else { (1, -size) })
        .map(|(_, png)| png)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><path d="M0 0h1v1H0z"/></svg>"#;
    /// One black pixel.
    const PNG: &[u8] = b"\x89PNG\x0d\x0a\x1a\x0a\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x00\x00\x00\x00:~\x9bU\x00\x00\x00\x0aIDATx\x9cc`\x00\x00\x00\x02\x00\x01H\xaf\xa4q\x00\x00\x00\x00IEND\xaeB`\x82";

    /// A data directory with the given files, deleted when dropped.
    struct Data(PathBuf);

    impl Data {
        fn new<T: AsRef<[u8]>>(test: &str, files: &[(&str, T)]) -> Data {
            let d = Data(std::env::temp_dir().join(format!("rgw-icon-{test}-{}", std::process::id())));
            for (path, text) in files {
                d.write(path, text);
            }
            d
        }

        fn write(&self, path: &str, data: impl AsRef<[u8]>) {
            let p = self.0.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        }

        fn cache(&self) -> Cache {
            Cache::of(vec![self.0.clone()])
        }

        fn find(&self, app_id: &str, px: i32) -> Option<String> {
            let p = self.cache().find(app_id, px)?;
            Some(p.strip_prefix(&self.0).unwrap().to_str().unwrap().into())
        }
    }

    impl Drop for Data {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn desktop_file_is_matched_by_name_then_by_class_or_case() {
        let d = Data::new(
            "match",
            &[
                ("applications/org.a.App.desktop", "[Desktop Entry]\nIcon=a\n"),
                (
                    "applications/b.desktop",
                    "[Desktop Entry]\nStartupWMClass=Bee\nIcon=b\n",
                ),
                ("pixmaps/a.png", ""),
                ("pixmaps/b.png", ""),
                ("pixmaps/plain.png", ""),
            ],
        );
        assert_eq!(d.find("org.a.App", 20).as_deref(), Some("pixmaps/a.png"));
        assert_eq!(d.find("Org.A.app", 20).as_deref(), Some("pixmaps/a.png"));
        assert_eq!(d.find("bee", 20).as_deref(), Some("pixmaps/b.png"));
        // No desktop file: the app id may itself name an icon.
        assert_eq!(d.find("plain", 20).as_deref(), Some("pixmaps/plain.png"));
        assert_eq!(d.find("unknown", 20), None);
        assert_eq!(d.find("", 20), None);
    }

    #[test]
    fn bitmap_is_the_smallest_that_is_large_enough() {
        let d = Data::new(
            "size",
            &[
                ("icons/hicolor/16x16/apps/a.png", ""),
                ("icons/hicolor/32x32/apps/a.png", ""),
                ("icons/hicolor/128x128/apps/a.png", ""),
                ("icons/hicolor/16x16/apps/b.png", ""),
                ("icons/hicolor/scalable/apps/b.svg", ""),
            ],
        );
        assert_eq!(d.find("a", 16).as_deref(), Some("icons/hicolor/16x16/apps/a.png"));
        assert_eq!(d.find("a", 20).as_deref(), Some("icons/hicolor/32x32/apps/a.png"));
        assert_eq!(d.find("a", 500).as_deref(), Some("icons/hicolor/128x128/apps/a.png"));
        assert_eq!(d.find("b", 16).as_deref(), Some("icons/hicolor/scalable/apps/b.svg"));
    }

    #[test]
    fn only_the_desktop_entry_group_counts() {
        let text = "[Desktop Entry]\nName=x\nIcon = main\n[Desktop Action new]\nIcon=action\nStartupWMClass=y\n";
        let d = Data::new("group", &[("applications/a.desktop", text)]);
        let e = Entry::read(&d.0.join("applications/a.desktop"), &mut String::new()).unwrap();
        assert_eq!(e.icon.as_deref(), Some("main"));
        assert_eq!(e.class, None);
    }

    #[test]
    fn windows_of_an_application_share_one_icon() {
        let d = Data::new("share", &[("pixmaps/a.png", PNG)]);
        let mut c = d.cache();
        let (first, second) = (c.get("a".into(), 20).unwrap(), c.get("a".into(), 20).unwrap());
        assert!(Rc::ptr_eq(&first, &second));
        assert!(!Rc::ptr_eq(&first, &c.get("a".into(), 40).unwrap()));
    }

    #[test]
    fn installed_application_is_found_once_the_directories_change() {
        let d = Data::new("install", &[("pixmaps/a.png", PNG)]);
        let mut c = d.cache();
        c.check();
        assert!(c.get("new".into(), 20).is_none());
        d.write(
            "applications/other.desktop",
            "[Desktop Entry]\nStartupWMClass=new\nIcon=a\n",
        );
        assert!(c.get("new".into(), 20).is_none());
        c.check();
        assert!(c.get("new".into(), 20).is_some());
    }

    #[test]
    fn least_recently_shown_icons_are_dropped() {
        let d = Data::new("bound", &[("pixmaps/a.png", PNG)]);
        let mut c = d.cache();
        let a = c.get("a".into(), 20).unwrap();
        for i in 0..2 * MAX {
            c.get(format!("app{i}"), 20);
            assert!(Rc::ptr_eq(&a, &c.get("a".into(), 20).unwrap()));
        }
        assert_eq!(c.icons.len(), MAX);
        // Not asked for while everything else is: read again afterwards.
        for i in 0..MAX {
            c.get(format!("other{i}"), 20);
        }
        assert!(!Rc::ptr_eq(&a, &c.get("a".into(), 20).unwrap()));
    }

    #[test]
    fn svg_icons_come_from_the_drawing_process() {
        let d = Data::new(
            "svg",
            &[
                ("pixmaps/a.svg", SVG),
                ("pixmaps/bad.svg", "<svg"),
                ("pixmaps/b.svg", SVG),
            ],
        );
        let mut c = d.cache();
        for id in ["a", "bad", "b"] {
            assert!(c.get(id.into(), 20).is_none());
        }
        let (keys, files): (Vec<Key>, Vec<PathBuf>) = std::mem::take(&mut c.wanted).into_iter().unzip();
        let args = std::iter::once("20".into()).chain(files.into_iter().map(Into::into));
        let mut out = Vec::new();
        draw_svgs(args, &mut out).unwrap();
        // The first pixel of the first icon, opaque black.
        assert_eq!(out[1..5], [0, 0, 0, 255]);
        // Cut off in the last icon, as if the process had died.
        c.store(keys, 20, &out[..out.len() - 1]);
        assert!(c.get("a".into(), 20).is_some());
        assert!(c.get("bad".into(), 20).is_none());
        assert!(c.get("b".into(), 20).is_none());
        assert!(c.wanted.is_empty());
    }
}
