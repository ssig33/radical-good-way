# radical-good-way

A Wayland compositor in Rust on top of wlroots 0.20.

![radical-good-way with two windows and waybar](docs/screenshot.png)

- Fast: rendering goes through `wlr_scene` (damage tracking, direct scanout), and window management is a handful of fixed rules.
- No animations, ever.
- Title bars are laid out with Pango, so Arabic and Japanese titles render well.
- Almost nothing to configure.
- WTFPL.

## Windows

Windows stack like on any ordinary desktop.

- Each window gets a title bar with its title and minimize / maximize / close buttons, and a 1 px border. The focused window's title bar and border are drawn in `active_color`; other windows' are light gray.
- Drag the title bar to move a window, drag an edge or corner to resize it, double-click the title bar to maximize or restore it. Dragging a maximized window's title bar restores it.
- Super+left-drag moves and Super+right-drag resizes any window from anywhere inside it.
- Clicking a window brings it to the front.
- Right-clicking a title bar or border opens the window menu: move to a workspace, minimize, maximize, fullscreen, close. Maximize and fullscreen also bring the window to the front, and a window moved to the workspace being shown gets the focus. Windows that draw their own title bar can open it too. A click outside the menu or any key closes it.
- New windows open at the size they ask for, centered on their parent window or on the output, and shrunk to fit if needed.
- Windows that draw their own title bar (GTK header bars, or clients that ask for client-side decorations) get no frame from us.
- Fullscreen covers the whole output, panels included.
- Title text is laid out with Pango, so Arabic titles are shaped and right-aligned.

## Workspaces

There is a fixed number of workspaces, named 1, 2, ... (4 unless the configuration says otherwise). They are shared by all outputs: showing a workspace shows its windows on every output. New windows open on the workspace being shown. Fullscreen windows stay on their workspace. Switching turns scene trees off and on and nothing else; nothing animates.

Focusing a window on another workspace, from a taskbar for example, shows that workspace.

Panels see and switch workspaces through ext-workspace-v1. In waybar, that is the `ext/workspaces` module:

```jsonc
"modules-left": ["ext/workspaces", "wlr/taskbar"],
"ext/workspaces": { "on-click": "activate" },
```

The window menu also opens from waybar's taskbar, for windows on any workspace. An activation that follows a right click on a panel opens the menu instead of focusing the window:

```jsonc
"wlr/taskbar": { "on-click": "activate", "on-click-right": "activate" },
```

## Keys

| Key | Action |
| --- | --- |
| Super+q | close window |
| Super+f | toggle fullscreen |
| Super+Left / Super+Right | left / right half |
| Super+Up | maximize |
| Super+Down | restore a maximized or half-screen window; minimize a normal one |
| Super+1..9, Super+0 | show workspace 1..9, 10 |
| Super+Shift+1..9, Super+Shift+0 | send the focused window to workspace 1..9, 10 |
| Alt+Tab, Super+Tab | list the windows on the workspace, most recently used first and minimized ones included, and select the next one; the selected window is outlined, and releasing Alt / Super focuses it |
| Ctrl+Alt+F1..F12 | switch VT |
| Super+Shift+e | quit |

The digit keys are the top row by position, whatever the layout puts on them.

Keys that run programs (a terminal, a launcher, volume, ...) are `bind` lines in the configuration; none are built in.

The keyboard layout comes from the usual `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_OPTIONS`, ... environment variables. Touchpads get tap-to-click.

## Configuration

`$XDG_CONFIG_HOME/radical-good-way/config` (usually `~/.config/radical-good-way/config`). Every line is optional. Lines starting with `#` are comments; a `#` anywhere else is part of the value. When a setting appears more than once, the last line wins; for `bind`, that means the last line for the same key. A line that cannot be used is reported on stderr and ignored.

```
# Output scale. Without it, each output gets a scale from its pixel density
# (110 DPI per 1.0, in steps of 0.25).
scale = 1.5
# Title bar font family. Without it, `sans-serif`.
font = Noto Sans
# Title bar and border color of the focused window.
active_color = #9b4dca
# Number of workspaces, 1 to 10. Without it, 4.
workspaces = 4
# Font families clients get for the generic names, most preferred first.
sans-serif = Noto Sans, Noto Sans CJK JP, Noto Color Emoji
serif = Noto Serif, Noto Serif CJK JP
monospace = Noto Sans Mono, Noto Sans Mono CJK JP
# Run a shell command on a key. May be repeated.
bind = Super+Return foot
bind = Super+Shift+s grim -g "$(slurp)"
bind = XF86AudioMute wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle
```

A `bind` line is the key, then the command, which is run with `/bin/sh -c`. The key is an XKB key name (`Return`, `d`, `Print`, `XF86AudioRaiseVolume`, ...) with any of `Super`, `Shift`, `Ctrl` and `Alt` in front, joined by `+`. A binding fires only when exactly those modifiers are held, and wins over the built-in key of the same combination.

`$XDG_CONFIG_HOME/radical-good-way/autostart`, if it exists, is run with `/bin/sh` at startup. Nothing else is started.

## Fonts

When the configuration has a `sans-serif`, `serif` or `monospace` line, the compositor writes a fontconfig file to `$XDG_RUNTIME_DIR` at startup and exports it as `FONTCONFIG_FILE` to everything it starts. The file includes the fontconfig file that was in effect before (`FONTCONFIG_FILE` if it was set, otherwise `/etc/fonts/fonts.conf`), then puts the listed families first for that generic name (`system-ui` follows `sans-serif`). A font that is asked for by its own name falls back to them as well. Without those lines, fontconfig is left alone.

## External tools

Panels, launchers and the like run as separate programs. The compositor implements the protocols they need:

| Tool | Protocols |
| --- | --- |
| waybar (including `wlr/taskbar` and `ext/workspaces`) | layer-shell, xdg-output, wlr-foreign-toplevel-management, ext-workspace |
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
sudo pacman -S --needed clang librsvg wlroots0.20 wlr-protocols xorg-xwayland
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
