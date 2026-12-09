# radical-good-way

A Wayland compositor in Rust on top of wlroots 0.20.

- Fast: rendering goes through `wlr_scene` (damage tracking, direct scanout), and window management is a handful of fixed rules.
- No animations, ever.
- Arabic, Japanese and Latin text render well out of the box.
- Almost nothing to configure.
- WTFPL.

## Window rules

- A normal window fills the usable area of its output (the area not reserved by panels such as waybar).
- Dialogs and fixed-size windows float, centered, at their own size.
- Super+Left / Super+Right put a window on the left / right half; Super+Up / Super+Down make it fill the output again.
- Fullscreen covers the whole output, panels included.
- The focused window has a 2 px border in `active_color`; other windows have a gray one. Clients are asked to leave out their title bars.

## Keys

| Key | Action |
| --- | --- |
| Super+Return | terminal (`$TERMINAL`, or `foot`) |
| Super+d | launcher (`fuzzel`, which lists desktop entries) |
| Super+q | close window |
| Super+f | toggle fullscreen |
| Super+Left / Super+Right | left / right half |
| Super+Up / Super+Down | fill the output |
| Alt+Tab, Super+Tab | next window |
| Print | screenshot of everything (`grim`) |
| Shift+Print, Super+Shift+s | screenshot of a region (`grim`, `slurp`) |
| volume keys | `wpctl` |
| brightness keys | `brightnessctl` |
| Ctrl+Alt+F1..F12 | switch VT |
| Super+Shift+e | quit |

The keyboard layout comes from the usual `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_OPTIONS`, ... environment variables. Touchpads get tap-to-click.

## Configuration

`$XDG_CONFIG_HOME/radical-good-way/config` (usually `~/.config/radical-good-way/config`). Every line is optional.

```
# Output scale. Without it, each output gets a scale from its pixel density
# (110 DPI per 1.0, in steps of 0.25).
scale = 1.5
# Preferred UI font family.
font = Noto Sans
# Border color of the focused window.
active_color = #3584e4
```

`$XDG_CONFIG_HOME/radical-good-way/autostart`, if it exists, is run with `/bin/sh` at startup. Without it, `waybar` is started.

## Fonts

At startup the compositor writes a fontconfig file to `$XDG_RUNTIME_DIR` and exports it as `FONTCONFIG_FILE` to everything it starts. It puts `font` first for `sans-serif` and `system-ui`, followed by Noto Sans, Noto Sans Arabic UI, Noto Sans CJK JP and Noto Color Emoji, and does the same for `serif` and `monospace`. Text tagged as Arabic, Persian or Urdu prefers a face designed for it. The system and user fontconfig files are still read after these rules.

## External tools

Panels, launchers and the like run as separate programs. The compositor implements the protocols they need:

| Tool | Protocols |
| --- | --- |
| waybar (including `wlr/taskbar`) | layer-shell, xdg-output, wlr-foreign-toplevel-management |
| fuzzel, mako, swaybg | layer-shell |
| wlr-randr | wlr-output-management |
| wlopm | wlr-output-power-management |
| grim, screen sharing | wlr-screencopy, ext-image-copy-capture, export-dmabuf |
| wl-clipboard, cliphist | wlr-data-control, ext-data-control |
| swayidle | ext-idle-notify, idle-inhibit |
| wtype | virtual-keyboard |

X11 programs run through Xwayland, which is started when the first one connects.

## Build and run

```
# plus a Rust toolchain (rustup or the rust package)
sudo pacman -S --needed clang wlroots0.20 wlr-protocols xorg-xwayland \
  foot fuzzel waybar grim slurp brightnessctl wireplumber \
  noto-fonts noto-fonts-cjk noto-fonts-emoji
cargo build --release
./target/release/radical-good-way    # from a TTY
```

`WLR_BACKENDS=headless WLR_RENDERER=pixman` runs it without a display, which is handy for trying things with `grim` and `wtype`.

## Measuring

`RGW_PERF=1` turns on the measurement points. Every 10 seconds, and at exit, each span's count, average and maximum time is written to stderr:

```
[perf] span                        count    avg(us)    max(us)
[perf] output.frame                   28      756.4     6717.7
[perf] scene.commit                   28      746.4     6709.1
[perf] input.key                       8      423.5     3271.3
```

To measure something else, put a span around it; it lasts until the value is dropped:

```rust
let _t = perf::span("my.thing");
```

`perf::record(name, ns)` records a duration measured some other way. When `RGW_PERF` is unset, a span costs one relaxed atomic load.

`RGW_DEBUG=1` turns on wlroots debug logging.

## License

WTFPL. See [LICENSE](LICENSE).
