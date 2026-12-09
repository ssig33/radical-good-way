//! The whole configuration: `$XDG_CONFIG_HOME/radical-good-way/config`
//!
//!     # output scale; omitted = chosen from each output's DPI
//!     scale = 1.5
//!     # title bar font family
//!     font = Noto Sans
//!     # title bar and border color of the focused window
//!     active_color = #9b4dca
//!     # font families clients get for the generic names, most preferred first
//!     sans-serif = Noto Sans, Noto Sans CJK JP, Noto Color Emoji
//!     serif = Noto Serif, Noto Serif CJK JP
//!     monospace = Noto Sans Mono, Noto Sans Mono CJK JP
//!     # run a shell command on a key; may be repeated
//!     bind = Super+Return foot
//!     bind = XF86AudioMute wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle

use crate::ffi::*;
use std::ffi::CString;
use std::path::PathBuf;

/// The modifiers a binding distinguishes.
pub const BIND_MODS: u32 = wlr_keyboard_modifier_WLR_MODIFIER_LOGO
    | wlr_keyboard_modifier_WLR_MODIFIER_SHIFT
    | wlr_keyboard_modifier_WLR_MODIFIER_CTRL
    | wlr_keyboard_modifier_WLR_MODIFIER_ALT;

pub struct Bind {
    pub mods: u32,
    /// Lower-case keysym.
    pub sym: u32,
    pub cmd: String,
}

pub struct Config {
    pub scale: Option<f64>,
    pub font: String,
    pub active_color: [f32; 4],
    pub sans_serif: Vec<String>,
    pub serif: Vec<String>,
    pub monospace: Vec<String>,
    pub binds: Vec<Bind>,
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("radical-good-way")
}

fn parse_color(s: &str) -> Option<[f32; 4]> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    let c = |shift: u32| ((v >> shift) & 0xff) as f32 / 255.0;
    Some([c(16), c(8), c(0), 1.0])
}

/// Shift turns `e` into `E`; bindings are compared in lower case.
pub fn lower(sym: u32) -> u32 {
    if (0x41..=0x5a).contains(&sym) { sym + 0x20 } else { sym }
}

/// `Super+Shift+s grim -g "$(slurp)"`: modifiers and an XKB key name, then the command.
fn parse_bind(s: &str) -> Option<Bind> {
    let (combo, cmd) = s.split_once(char::is_whitespace)?;
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = combo.split('+').collect();
    let key = CString::new(parts.pop()?).ok()?;
    let mut mods = 0;
    for m in parts {
        mods |= match m.to_ascii_lowercase().as_str() {
            "super" => wlr_keyboard_modifier_WLR_MODIFIER_LOGO,
            "shift" => wlr_keyboard_modifier_WLR_MODIFIER_SHIFT,
            "ctrl" => wlr_keyboard_modifier_WLR_MODIFIER_CTRL,
            "alt" => wlr_keyboard_modifier_WLR_MODIFIER_ALT,
            _ => return None,
        };
    }
    let sym = unsafe { xkb_keysym_from_name(key.as_ptr(), xkb_keysym_flags_XKB_KEYSYM_CASE_INSENSITIVE) };
    if sym == 0 {
        return None;
    }
    Some(Bind {
        mods,
        sym: lower(sym),
        cmd: cmd.to_string(),
    })
}

fn parse_families(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(String::from)
        .collect()
}

impl Config {
    pub fn load() -> Config {
        let mut cfg = Config {
            scale: None,
            font: "sans-serif".into(),
            active_color: parse_color("#9b4dca").unwrap(),
            sans_serif: Vec::new(),
            serif: Vec::new(),
            monospace: Vec::new(),
            binds: Vec::new(),
        };
        let Ok(text) = std::fs::read_to_string(dir().join("config")) else {
            return cfg;
        };
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "scale" => cfg.scale = v.parse().ok().filter(|s: &f64| *s > 0.0),
                "font" if !v.is_empty() => cfg.font = v.to_string(),
                "active_color" if parse_color(v).is_some() => cfg.active_color = parse_color(v).unwrap(),
                "sans-serif" => cfg.sans_serif = parse_families(v),
                "serif" => cfg.serif = parse_families(v),
                "monospace" => cfg.monospace = parse_families(v),
                "bind" if parse_bind(v).is_some() => cfg.binds.extend(parse_bind(v)),
                _ => eprintln!("radical-good-way: ignoring config line: {line}"),
            }
        }
        cfg
    }
}
