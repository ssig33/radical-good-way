# AGENTS.md

radical-good-way is a Wayland compositor written in Rust on top of wlroots 0.20. README.md describes what it does for users; this file is for people and agents changing the code.

## Principles

Every change has to fit these. When a change would break one of them, ask first.

- Fast. Rendering goes through `wlr_scene`. Do not add work to the per-frame path or per-motion path without a reason, and measure it (see "Measuring").
- No animations of any kind.
- Text in any script, Arabic and Japanese included, renders well by default. Anything the compositor draws uses Pango; clients get the font preferences in the config through `src/fonts.rs`.
- Very few settings. The config file has `scale`, `font`, `active_color`, `workspaces`, the font families for `sans-serif`, `serif` and `monospace`, and `bind`. Do not add a setting when a fixed, sensible behavior will do.
- No built-in choice of external programs or fonts. Keys that run programs and font families come from the config and have no defaults.
- Panels, launchers, notifications and the like stay external programs. The compositor implements the Wayland protocols they need instead of doing their job.
- License is WTFPL.

## Layout

| File | Contents |
| --- | --- |
| `build.rs`, `wrapper.h` | bindgen over the wlroots headers; generates the protocol headers wlroots needs |
| `src/main.rs` | `Server`, startup, protocol globals, child processes, scene tree order (`T_*`) |
| `src/listener.rs` | `wl_signal` to Rust closure glue (`Listeners`), `wl_list` iteration |
| `src/output.rs` | outputs, scale, when to composite, output management (wlr-randr), output power (wlopm) |
| `src/capture.rs` | screen captures into shared memory, without making the main thread wait |
| `src/view.rs` | windows (xdg-shell and Xwayland), placement, focus, move/resize grabs, frame hit-testing |
| `src/deco.rs` | title bar and window list rendering with cairo and Pango into a `wlr_buffer` |
| `src/switcher.rs` | window list and outline shown during Alt+Tab |
| `src/menu.rs` | window menu, opened from title bars and from a panel's taskbar |
| `src/icon.rs` | application icons for the window list: lookup through desktop files and the hicolor theme, cache, the process that draws SVG files |
| `src/cursor.rs` | cursor images, read from the xcursor theme one by one as they are shown |
| `src/workspace.rs` | workspaces: per-workspace scene trees, switching, ext-workspace-v1 |
| `src/layer.rs` | layer-shell |
| `src/input.rs` | keyboards, pointer, key bindings, pointer hit-testing |
| `src/ime.rs` | text-input-v3 to input-method-v2 relay (fcitx5 and other IMEs) |
| `src/fonts.rs` | fontconfig file exported to clients when the config lists font families |
| `src/config.rs` | config file |
| `src/perf.rs` | measurement points |

## Code conventions

- wlroots is used directly through the bindgen bindings in `crate::ffi`. There is no safe wrapper; keep `unsafe` blocks around the FFI calls and keep the Rust side simple.
- The compositor is single-threaded, except that a thread in `src/capture.rs` writes captured pixels to clients. Global state is reached with `srv()`.
- Objects that wlroots owns (windows, layer surfaces, popups, ...) are `Box::into_raw`'d Rust structs whose listeners capture the raw pointer. On destroy, unlink every listener (`Listeners::unlink_all`) and free the box with `defer_drop`, never directly: the closure that is running may belong to it.
- wlroots asserts that nothing listens to an object when it is destroyed. Unlink listeners before the object goes away, including at exit (see the end of `run` in `src/main.rs`).
- Scene nodes whose `data` is non-null point to a struct that starts with `Tag` (`View` or `LayerSurface`). Hit-testing climbs the scene tree to find them.
- Code, comments and commit messages are in English. Commit messages are short and say what changed.

## Building

```
cargo build --release
cargo test
```

Needs clang, wlroots0.20, wlr-protocols, pango and cairo, and librsvg at run time. `cargo fmt` uses `rustfmt.toml`.

## Trying it without a display

```
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=1 ./target/release/radical-good-way
```

Point `XDG_CONFIG_HOME` at a scratch directory with its own `radical-good-way/autostart` so the run does not use the user's config. Then, with `WAYLAND_DISPLAY` set to the new socket:

- `grim` takes screenshots.
- `wtype` sends keys, e.g. `wtype -M logo -k Return -m logo`.
- `wlrctl pointer move` / `click` moves and clicks the pointer. Dragging needs a small client of wlr-virtual-pointer that sends button down, motion and button up.
- `wlr-randr` and `wlopm` exercise output management and output power.

When the config lists font families, children of the compositor get `FONTCONFIG_FILE`; clients started by hand need it set to the same file, `$XDG_RUNTIME_DIR/radical-good-way-fonts-<hash of its content>.conf`, to render the same way. The file is not removed at exit, so programs that outlive the compositor keep a path that exists.

When stopping a test instance, kill it by PID. A pattern that matches the binary's path also matches the user's real session.

## Measuring

`RGW_PERF=1` prints, every 10 seconds and at exit, each span's count, average and maximum time. Add a span with `let _t = perf::span("name");`; it lasts until `_t` is dropped. `perf::record(name, ns)` records a duration measured some other way. `RGW_DEBUG=1` turns on wlroots debug logging.
