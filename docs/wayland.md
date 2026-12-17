# Linux Wayland and X11 Guide

On Linux, DeskDive detects your display server automatically and checks that it actually answers, so a Wayland desktop that also exposes XWayland is recognized cleanly. Run `deskdive doctor` to inspect what was detected and why.

## Session selection and prompts

In rare ambiguous cases (such as a nested compositor), an interactive terminal asks once and remembers your choice if you answer `y` to `"Remember this choice?"`. In non-interactive contexts (pipes, or `deskdive mcp` where stdin carries JSON-RPC), DeskDive uses what the session declares and logs the chosen backend and override options.

Passing an unrecognized value in `DESKDIVE_SESSION`, or naming a session with `--session` or `DESKDIVE_SESSION` that cannot start, returns an explicit error. `deskdive mcp` and `deskdive run --headless` can still start without desktop actions when no display backend is usable, logging why desktop control is unavailable.

```sh
deskdive run --session wayland                  # choose explicitly (also: --session x11)
DESKDIVE_SESSION=x11 deskdive run               # override from environment
deskdive run --forget-session                   # clear a remembered choice
deskdive mcp --print-config --session wayland   # keep --session in the printed MCP command
```

## Native Wayland status (`--features wayland`)

Native Wayland support is in active development behind the `wayland` Cargo feature. Building it requires PipeWire development headers, pkg-config and libclang (on Debian/Ubuntu install `libpipewire-0.3-dev pkg-config libclang-dev`).

```sh
cargo install --locked --features wayland --git https://github.com/lymvista/DeskDive
```

Current native Wayland capabilities:

- **Screen capture**: Supported via the ScreenCast portal and PipeWire on GNOME, via `grim` on wlroots compositors (such as Sway and Hyprland) and via KWin's `org.kde.KWin.ScreenShot2` interface on KDE Plasma (with `spectacle` as a startup or runtime fallback). KDE captures each output at its native pixel resolution and reports its real scale factor.
- **KDE Plasma registration**: Run `deskdive register` once (or `deskdive register --overwrite` to update an existing entry while keeping unrelated keys) so KWin authorizes `ScreenShot2` in `~/.local/share/applications/deskdive.desktop`. `deskdive doctor` checks whether the entry is present without modifying it.
- **Read-only safety guardrail**: Native Wayland pointer/keyboard injection and native Wayland HUD rendering are not merged on `main` yet (slated for `v0.4.0`). Because DeskDive cannot show a local `Confirm` overlay or let physical input take back control on native Wayland without input control, sessions without input support refuse desktop-mutating actions (clicks, typing, opening URLs, launching apps, and focusing windows) and allow only screen observation, annotation, waiting, and stopping.

Until native Wayland HUD and input support ship, Wayland desktops that provide XWayland continue to use XWayland by default (`deskdive doctor` reports which path is active). Pass `--session wayland` to test native Wayland capture directly.

### GNOME and the ScreenCast portal

At runtime, start PipeWire and install a ScreenCast implementation such as `xdg-desktop-portal-gnome`.

Other compositors can also use the portal when grim is missing or reports an unsupported capture protocol and a session bus is available. On GNOME, select native Wayland explicitly when XWayland is available. XWayland cannot see native windows and can return a black frame.

```sh
deskdive doctor --session wayland
deskdive run --session wayland
```

Choose the monitors to share in the system dialog. The diagnostic opens a real stream and reports pixel dimensions and scale for each shared monitor. It can take up to 90 seconds to grant access. Capture uses the latest CPU-readable PipeWire frames. DMA-BUF-only streams are unsupported. Restart DeskDive after changing the display layout or stopping sharing.

On portals supporting persistent grants, DeskDive saves the returned restore token with mode `0600` in `$XDG_STATE_HOME/deskdive/portal-token` (default `~/.local/state/deskdive/portal-token`). Later runs can reuse the selection without a dialog. Delete this file to choose again. Revoke access in the desktop's sharing controls. The portal grants screen observation only. Input injection and the native HUD remain unavailable.
