//! Font defaults for every client: a fontconfig file that puts the configured
//! UI font first and then fonts that cover Arabic, CJK and emoji, so that
//! mixed Latin / Arabic / Japanese text renders well without any setup.
//! Bidi and shaping are the toolkits' job (Pango/HarfBuzz, Qt, Chromium);
//! they only need fonts that actually cover the script.

use std::path::PathBuf;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn alias(generic: &str, families: &[&str]) -> String {
    let fams: String = families
        .iter()
        .map(|f| format!("<family>{}</family>", escape(f)))
        .collect();
    format!("  <alias binding=\"strong\"><family>{generic}</family><prefer>{fams}</prefer></alias>\n")
}

pub fn generate(font: &str) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n<fontconfig>\n",
    );
    // These come before the system configuration, so they win over its preferences.
    x += &alias(
        "sans-serif",
        &[
            font,
            "Noto Sans",
            "Noto Sans Arabic UI",
            "Noto Sans Arabic",
            "Noto Sans CJK JP",
            "Noto Color Emoji",
        ],
    );
    x += &alias(
        "serif",
        &[
            "Noto Serif",
            "Noto Naskh Arabic",
            "Noto Serif CJK JP",
            "Noto Color Emoji",
        ],
    );
    x += &alias(
        "monospace",
        &[
            "Noto Sans Mono",
            "Noto Sans Arabic UI",
            "Noto Sans Mono CJK JP",
            "Noto Color Emoji",
        ],
    );
    x += &alias(
        "system-ui",
        &[
            font,
            "Noto Sans",
            "Noto Sans Arabic UI",
            "Noto Sans CJK JP",
            "Noto Color Emoji",
        ],
    );
    // Text tagged as Arabic gets the Arabic face even for its Latin parts' neighbours.
    for (lang, fam) in [
        ("ar", "Noto Sans Arabic UI"),
        ("fa", "Noto Sans Arabic UI"),
        ("ur", "Noto Nastaliq Urdu"),
    ] {
        x += &format!(
            "  <match target=\"pattern\"><test name=\"lang\" compare=\"contains\"><string>{lang}</string></test><test name=\"family\"><string>sans-serif</string></test><edit name=\"family\" mode=\"prepend\"><string>{fam}</string></edit></match>\n"
        );
    }
    x += "  <include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>\n</fontconfig>\n";
    x
}

/// Write the file and point `FONTCONFIG_FILE` at it for everything we spawn.
pub fn install(font: &str) {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("radical-good-way-{}-fonts.conf", std::process::id()));
    match std::fs::write(&path, generate(font)) {
        Ok(()) => unsafe { std::env::set_var("FONTCONFIG_FILE", &path) },
        Err(e) => eprintln!("radical-good-way: cannot write {}: {e}", path.display()),
    }
}
