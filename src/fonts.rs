//! Font preferences for every client: when the config lists families for the
//! generic names, a fontconfig file that puts them first is exported as
//! `FONTCONFIG_FILE` to everything we start.
//! Bidi and shaping are the toolkits' job (Pango/HarfBuzz, Qt, Chromium);
//! they only need fonts that actually cover the script.

use crate::config::Config;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static INSTALLED: AtomicBool = AtomicBool::new(false);

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Families that stand for a kind of font no generic name's list should replace.
const OTHER_GENERICS: [&str; 3] = ["cursive", "fantasy", "math"];

/// Put `families` before `generic` wherever a pattern has it. They bind strongly
/// so that they win over the language, but still come after the family that
/// was asked for.
fn rule(generic: &str, families: &[String]) -> String {
    if families.is_empty() {
        return String::new();
    }
    let others: String = OTHER_GENERICS
        .iter()
        .map(|g| format!("<test qual=\"all\" name=\"family\" compare=\"not_eq\"><string>{g}</string></test>"))
        .collect();
    let fams: String = families
        .iter()
        .map(|f| format!("<string>{}</string>", escape(f)))
        .collect();
    format!(
        "  <match target=\"pattern\"><test qual=\"any\" name=\"family\"><string>{generic}</string></test>{others}<edit name=\"family\" mode=\"prepend\" binding=\"strong\">{fams}</edit></match>\n"
    )
}

/// `next` is the fontconfig file that would have been read without ours.
fn generate(cfg: &Config, next: &str) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n<fontconfig>\n",
    );
    x += &format!("  <include ignore_missing=\"yes\">{}</include>\n", escape(next));
    // These come after the rest of the configuration: by then it has added the
    // generic name to patterns that ask for a family (`Adwaita Sans` is
    // `system-ui`), and an emoji font in a list does not turn the whole
    // pattern into a request for emoji.
    x += &rule("sans-serif", &cfg.sans_serif);
    x += &rule("system-ui", &cfg.sans_serif);
    x += &rule("serif", &cfg.serif);
    x += &rule("monospace", &cfg.monospace);
    x += "</fontconfig>\n";
    x
}

/// The file's name. It follows from the content, so that a compositor started
/// again with the same configuration writes the same file, and programs that
/// outlive a compositor keep a `FONTCONFIG_FILE` that exists.
fn file_name(content: &str) -> String {
    let mut h = DefaultHasher::new();
    content.hash(&mut h);
    format!("radical-good-way-fonts-{:016x}.conf", h.finish())
}

/// Write the file and point `FONTCONFIG_FILE` at it for everything we spawn.
/// It stays when the compositor exits.
pub fn install(cfg: &Config) {
    if cfg.sans_serif.is_empty() && cfg.serif.is_empty() && cfg.monospace.is_empty() {
        return;
    }
    let next = std::env::var("FONTCONFIG_FILE").unwrap_or_else(|_| "/etc/fonts/fonts.conf".into());
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let content = generate(cfg, &next);
    let path = dir.join(file_name(&content));
    // Programs may be reading the file a previous compositor wrote.
    let written = std::fs::read_to_string(&path).is_ok_and(|old| old == content);
    match if written {
        Ok(())
    } else {
        std::fs::write(&path, content)
    } {
        Ok(()) => {
            unsafe { std::env::set_var("FONTCONFIG_FILE", &path) };
            INSTALLED.store(true, Ordering::Relaxed);
        }
        Err(e) => eprintln!("radical-good-way: cannot write {}: {e}", path.display()),
    }
}

/// Whether `install` exported a file.
pub fn installed() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_families_follow_the_included_configuration() {
        let x = generate(
            &Config::parse("sans-serif = A, B\nmonospace = M\n"),
            "/etc/fonts/fonts.conf",
        );
        let rule = |generic: &str, fams: &str| {
            format!(
                "<test qual=\"any\" name=\"family\"><string>{generic}</string></test>\
                 <test qual=\"all\" name=\"family\" compare=\"not_eq\"><string>cursive</string></test>\
                 <test qual=\"all\" name=\"family\" compare=\"not_eq\"><string>fantasy</string></test>\
                 <test qual=\"all\" name=\"family\" compare=\"not_eq\"><string>math</string></test>\
                 <edit name=\"family\" mode=\"prepend\" binding=\"strong\">{fams}</edit>"
            )
        };
        let sans = rule("sans-serif", "<string>A</string><string>B</string>");
        let ui = rule("system-ui", "<string>A</string><string>B</string>");
        let mono = rule("monospace", "<string>M</string>");
        let include = "<include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>";
        assert!(x.contains(&sans) && x.contains(&ui) && x.contains(&mono));
        assert!(!x.contains("<string>serif</string>"));
        assert!(x.find(include).unwrap() < x.find(&sans).unwrap());
        assert!(x.trim_end().ends_with("</fontconfig>"));
    }

    #[test]
    fn file_is_named_after_its_content() {
        assert_eq!(file_name("a"), file_name("a"));
        assert_ne!(file_name("a"), file_name("b"));
    }

    #[test]
    fn names_are_escaped() {
        let x = generate(&Config::parse("serif = A&B <C>\n"), "/tmp/a&b.conf");
        assert!(x.contains("<string>A&amp;B &lt;C&gt;</string>"));
        assert!(x.contains(">/tmp/a&amp;b.conf</include>"));
    }
}
