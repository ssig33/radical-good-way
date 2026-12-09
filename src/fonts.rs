//! Font preferences for every client: when the config lists families for the
//! generic names, a fontconfig file that puts them first is exported as
//! `FONTCONFIG_FILE` to everything we start.
//! Bidi and shaping are the toolkits' job (Pango/HarfBuzz, Qt, Chromium);
//! they only need fonts that actually cover the script.

use crate::config::Config;
use std::path::PathBuf;
use std::sync::OnceLock;

static PATH: OnceLock<PathBuf> = OnceLock::new();

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn alias(generic: &str, families: &[String]) -> String {
    if families.is_empty() {
        return String::new();
    }
    let fams: String = families
        .iter()
        .map(|f| format!("<family>{}</family>", escape(f)))
        .collect();
    format!("  <alias binding=\"strong\"><family>{generic}</family><prefer>{fams}</prefer></alias>\n")
}

/// `next` is the fontconfig file that would have been read without ours.
fn generate(cfg: &Config, next: &str) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n<fontconfig>\n",
    );
    // These come before the rest of the configuration, so they win over its preferences.
    x += &alias("sans-serif", &cfg.sans_serif);
    x += &alias("system-ui", &cfg.sans_serif);
    x += &alias("serif", &cfg.serif);
    x += &alias("monospace", &cfg.monospace);
    x += &format!(
        "  <include ignore_missing=\"yes\">{}</include>\n</fontconfig>\n",
        escape(next)
    );
    x
}

/// Write the file and point `FONTCONFIG_FILE` at it for everything we spawn.
pub fn install(cfg: &Config) {
    if cfg.sans_serif.is_empty() && cfg.serif.is_empty() && cfg.monospace.is_empty() {
        return;
    }
    let next = std::env::var("FONTCONFIG_FILE").unwrap_or_else(|_| "/etc/fonts/fonts.conf".into());
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("radical-good-way-{}-fonts.conf", std::process::id()));
    match std::fs::write(&path, generate(cfg, &next)) {
        Ok(()) => {
            unsafe { std::env::set_var("FONTCONFIG_FILE", &path) };
            let _ = PATH.set(path);
        }
        Err(e) => eprintln!("radical-good-way: cannot write {}: {e}", path.display()),
    }
}

/// Whether `install` exported a file.
pub fn installed() -> bool {
    PATH.get().is_some()
}

/// Delete the file `install` wrote.
pub fn remove() {
    if let Some(p) = PATH.get() {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_families_come_first_and_the_rest_is_included() {
        let x = generate(
            &Config::parse("sans-serif = A, B\nmonospace = M\n"),
            "/etc/fonts/fonts.conf",
        );
        let sans = "<alias binding=\"strong\"><family>sans-serif</family><prefer><family>A</family><family>B</family></prefer></alias>";
        let ui = "<alias binding=\"strong\"><family>system-ui</family><prefer><family>A</family><family>B</family></prefer></alias>";
        let mono = "<alias binding=\"strong\"><family>monospace</family><prefer><family>M</family></prefer></alias>";
        let include = "<include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>";
        assert!(x.contains(sans) && x.contains(ui) && x.contains(mono));
        assert!(!x.contains("<family>serif</family>"));
        assert!(x.find(sans).unwrap() < x.find(include).unwrap());
        assert!(x.trim_end().ends_with("</fontconfig>"));
    }

    #[test]
    fn names_are_escaped() {
        let x = generate(&Config::parse("serif = A&B <C>\n"), "/tmp/a&b.conf");
        assert!(x.contains("<family>A&amp;B &lt;C&gt;</family>"));
        assert!(x.contains(">/tmp/a&amp;b.conf</include>"));
    }
}
