//! The whole configuration: `$XDG_CONFIG_HOME/radical-good-way/config`
//!
//!     # output scale; omitted = chosen from each output's DPI
//!     scale = 1.5
//!     # title bar font family
//!     font = Noto Sans
//!     # title bar and border color of the focused window
//!     active_color = #9b4dca
//!     # number of workspaces, 1 to 10
//!     workspaces = 4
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
    pub workspaces: usize,
}

/// Super+1 .. Super+9 and Super+0 reach this many workspaces.
pub const MAX_WORKSPACES: usize = 10;

pub fn dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("radical-good-way")
}

fn parse_color(s: &str) -> Option<[f32; 4]> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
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
        let text = std::fs::read_to_string(dir().join("config")).unwrap_or_default();
        Config::parse(&text)
    }

    /// Lines that cannot be used are reported and leave the setting as it was.
    pub fn parse(text: &str) -> Config {
        let mut cfg = Config {
            scale: None,
            font: "sans-serif".into(),
            active_color: parse_color("#9b4dca").unwrap(),
            sans_serif: Vec::new(),
            serif: Vec::new(),
            monospace: Vec::new(),
            binds: Vec::new(),
            workspaces: 4,
        };
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let applied = match line.split_once('=') {
                Some((k, v)) => cfg.apply(k.trim(), v.trim()),
                None => false,
            };
            if !applied {
                eprintln!("radical-good-way: ignoring config line: {line}");
            }
        }
        cfg
    }

    fn apply(&mut self, k: &str, v: &str) -> bool {
        match k {
            "scale" => match v.parse::<f64>() {
                Ok(s) if s.is_finite() && s > 0.0 => self.scale = Some(s),
                _ => return false,
            },
            "workspaces" => match v.parse::<usize>() {
                Ok(n) if (1..=MAX_WORKSPACES).contains(&n) => self.workspaces = n,
                _ => return false,
            },
            "font" if !v.is_empty() => self.font = v.to_string(),
            "active_color" => match parse_color(v) {
                Some(c) => self.active_color = c,
                None => return false,
            },
            "sans-serif" => self.sans_serif = parse_families(v),
            "serif" => self.serif = parse_families(v),
            "monospace" => self.monospace = parse_families(v),
            "bind" => match parse_bind(v) {
                Some(b) => {
                    // Like every other setting, a later line for the same key wins.
                    self.binds.retain(|x| (x.mods, x.sym) != (b.mods, b.sym));
                    self.binds.push(b);
                }
                None => return false,
            },
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGO: u32 = wlr_keyboard_modifier_WLR_MODIFIER_LOGO;
    const SHIFT: u32 = wlr_keyboard_modifier_WLR_MODIFIER_SHIFT;
    const CTRL: u32 = wlr_keyboard_modifier_WLR_MODIFIER_CTRL;
    const ALT: u32 = wlr_keyboard_modifier_WLR_MODIFIER_ALT;

    #[test]
    fn empty_config_has_no_programs_or_fonts() {
        let c = Config::parse("");
        assert_eq!(c.scale, None);
        assert_eq!(c.font, "sans-serif");
        assert!(c.binds.is_empty());
        assert!(c.sans_serif.is_empty() && c.serif.is_empty() && c.monospace.is_empty());
    }

    #[test]
    fn reads_every_setting() {
        let c = Config::parse(
            "# comment\n\n  scale = 1.5\nfont = Noto Sans\nactive_color = #ff8000\n\
             sans-serif = A, B\nserif = C\nmonospace = D\nbind = Super+Return foot\nworkspaces = 9\n",
        );
        assert_eq!(c.scale, Some(1.5));
        assert_eq!(c.font, "Noto Sans");
        assert_eq!(c.active_color, [1.0, 128.0 / 255.0, 0.0, 1.0]);
        assert_eq!(c.sans_serif, ["A", "B"]);
        assert_eq!(c.serif, ["C"]);
        assert_eq!(c.monospace, ["D"]);
        assert_eq!(c.binds.len(), 1);
        assert_eq!(c.binds[0].sym, XKB_KEY_Return);
        assert_eq!(c.workspaces, 9);
    }

    #[test]
    fn bad_values_keep_the_previous_setting() {
        let c = Config::parse(
            "scale = 2\nscale = abc\nscale = 0\nscale = -1\nscale = inf\nscale = NaN\n\
             active_color = #123456\nactive_color = red\nfont = X\nfont =\n",
        );
        assert_eq!(c.scale, Some(2.0));
        assert_eq!(c.active_color, parse_color("#123456").unwrap());
        assert_eq!(c.font, "X");
    }

    #[test]
    fn workspaces_between_1_and_10() {
        assert_eq!(Config::parse("workspaces = 1").workspaces, 1);
        assert_eq!(Config::parse("workspaces = 10").workspaces, 10);
        assert_eq!(Config::parse("workspaces = 6\nworkspaces = 0").workspaces, 6);
        assert_eq!(Config::parse("workspaces = 6\nworkspaces = 11").workspaces, 6);
        assert_eq!(Config::parse("workspaces = 6\nworkspaces = -1").workspaces, 6);
        assert_eq!(Config::parse("workspaces = 6\nworkspaces = two").workspaces, 6);
    }

    #[test]
    fn lines_without_equals_and_unknown_keys_are_skipped() {
        let c = Config::parse("scale 2\nbind\nwallpaper = x.png\nfont = Y\n");
        assert_eq!(c.scale, None);
        assert!(c.binds.is_empty());
        assert_eq!(c.font, "Y");
    }

    #[test]
    fn binds_accumulate_in_order() {
        let c = Config::parse("bind = Super+a one\nbind = nosuchkey two\nbind = Super+b three\n");
        let cmds: Vec<&str> = c.binds.iter().map(|b| b.cmd.as_str()).collect();
        assert_eq!(cmds, ["one", "three"]);
    }

    #[test]
    fn a_later_bind_for_the_same_key_wins() {
        let c = Config::parse("bind = Super+a one\nbind = Super+Shift+a two\nbind = Super+A three\n");
        let binds: Vec<(u32, &str)> = c.binds.iter().map(|b| (b.mods, b.cmd.as_str())).collect();
        assert_eq!(binds, [(LOGO | SHIFT, "two"), (LOGO, "three")]);
    }

    #[test]
    fn color() {
        assert_eq!(parse_color("#000000"), Some([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(parse_color("#FFffFF"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(parse_color("ffffff"), None);
        assert_eq!(parse_color("#fff"), None);
        assert_eq!(parse_color("#gggggg"), None);
        assert_eq!(parse_color("#+fffff"), None);
    }

    #[test]
    fn bind_modifiers_and_key() {
        let b = parse_bind("Super+Shift+s grim -g \"$(slurp)\"").unwrap();
        assert_eq!(b.mods, LOGO | SHIFT);
        assert_eq!(b.sym, XKB_KEY_s);
        assert_eq!(b.cmd, "grim -g \"$(slurp)\"");

        let b = parse_bind("ctrl+ALT+Delete   cmd  ").unwrap();
        assert_eq!(b.mods, CTRL | ALT);
        assert_eq!(b.sym, XKB_KEY_Delete);
        assert_eq!(b.cmd, "cmd");

        let b = parse_bind("XF86AudioMute wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle").unwrap();
        assert_eq!(b.mods, 0);
        assert_eq!(b.sym, XKB_KEY_XF86AudioMute);
    }

    #[test]
    fn bind_letters_are_lower_case() {
        assert_eq!(parse_bind("Super+S x").unwrap().sym, XKB_KEY_s);
        assert_eq!(lower(XKB_KEY_S), XKB_KEY_s);
        assert_eq!(lower(XKB_KEY_s), XKB_KEY_s);
        assert_eq!(lower(XKB_KEY_1), XKB_KEY_1);
    }

    #[test]
    fn bad_binds() {
        assert!(parse_bind("Super+Return").is_none());
        assert!(parse_bind("Super+Return   ").is_none());
        assert!(parse_bind("Hyper+Return foot").is_none());
        assert!(parse_bind("Super+NoSuchKey foot").is_none());
        assert!(parse_bind("Super+ foot").is_none());
    }

    #[test]
    fn families() {
        assert_eq!(parse_families(" A B , C,, "), ["A B", "C"]);
        assert!(parse_families("").is_empty());
    }
}
