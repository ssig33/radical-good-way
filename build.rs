use std::path::PathBuf;
use std::process::Command;

fn pkg_config(args: &[&str]) -> String {
    let out = Command::new("pkg-config").args(args).output().expect("pkg-config");
    assert!(out.status.success(), "pkg-config {args:?} failed");
    String::from_utf8(out.stdout).unwrap()
}

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let pkgs = [
        "wlroots-0.20",
        "wayland-server",
        "xkbcommon",
        "pixman-1",
        "libdrm",
        "xcb",
        "xcb-icccm",
        "libinput",
    ];

    // wlroots headers include generated protocol headers by name.
    let wlr_protocols = pkg_config(&["--variable=pkgdatadir", "wlr-protocols"]);
    for name in ["wlr-layer-shell-unstable-v1", "wlr-output-power-management-unstable-v1"] {
        let xml = format!("{}/unstable/{name}.xml", wlr_protocols.trim());
        let header = out.join(format!("{name}-protocol.h"));
        let st = Command::new("wayland-scanner")
            .args(["server-header", &xml, header.to_str().unwrap()])
            .status()
            .expect("wayland-scanner");
        assert!(st.success());
    }
    let wl_protocols = pkg_config(&["--variable=pkgdatadir", "wayland-protocols"]);
    let xml = format!("{}/staging/ext-workspace/ext-workspace-v1.xml", wl_protocols.trim());
    std::fs::create_dir_all(out.join("wayland-protocols")).unwrap();
    let header = out.join("wayland-protocols/ext-workspace-v1-enum.h");
    let st = Command::new("wayland-scanner")
        .args(["enum-header", &xml, header.to_str().unwrap()])
        .status()
        .expect("wayland-scanner");
    assert!(st.success());

    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_arg(format!("-I{}", out.display()))
        .allowlist_function("wlr_.*|wl_.*|xkb_.*|pixman_region32_.*|libinput_device_config_tap_set_enabled")
        .allowlist_type("wlr_.*|wl_.*|xkb_.*|ext_workspace_.*")
        .allowlist_var("WLR_.*|WL_.*|XKB_.*")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    for flag in pkg_config(&["--cflags"].iter().copied().chain(pkgs).collect::<Vec<_>>()).split_whitespace() {
        builder = builder.clang_arg(flag);
    }
    builder
        .generate()
        .expect("bindgen")
        .write_to_file(out.join("bindings.rs"))
        .unwrap();

    for flag in pkg_config(&["--libs"].iter().copied().chain(pkgs).collect::<Vec<_>>()).split_whitespace() {
        if let Some(lib) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        } else if let Some(dir) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search={dir}");
        }
    }
    println!("cargo:rerun-if-changed=wrapper.h");
}
