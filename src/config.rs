//! The whole configuration: `$XDG_CONFIG_HOME/radical-good-way/config`
//!
//!     # output scale; omitted = chosen from each output's DPI
//!     scale = 1.5
//!     # preferred UI font family
//!     font = Noto Sans
//!     # title bar and border color of the focused window
//!     active_color = #3584e4

use std::path::PathBuf;

pub struct Config {
    pub scale: Option<f64>,
    pub font: String,
    pub active_color: [f32; 4],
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

impl Config {
    pub fn load() -> Config {
        let mut cfg = Config {
            scale: None,
            font: "Noto Sans".into(),
            active_color: parse_color("#3584e4").unwrap(),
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
                _ => eprintln!("radical-good-way: ignoring config line: {line}"),
            }
        }
        cfg
    }
}
