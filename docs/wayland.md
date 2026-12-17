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

## Optional physical takeover on native Wayland

With a Linux `--features wayland` build, set `DESKDIVE_WAYLAND_MONITOR=1` for the process that should monitor physical input. Check access first:

```sh
DESKDIVE_WAYLAND_MONITOR=1 deskdive doctor --session wayland
DESKDIVE_WAYLAND_MONITOR=1 deskdive mcp --session wayland
```

This is off by default. Linux evdev can see input in **other applications**, including password fields. DeskDive opens event devices read-only and passes on only generic key activity and Escape, pointer motion, buttons and scrolling. It does not record typed text or grab devices. Access to the `input` group grants broad privileges. Use a trusted local account and avoid running DeskDive as root.

`doctor` checks read access. An input remapper that grabs a device exclusively can prevent delivery even when this check passes. DeskDive also listens to Glide virtual pointers for interruption only. Their buttons, motion and scroll can pause work. They cannot supply keys, count as physical hardware or approve actions. Other virtual devices are ignored. Verify takeover with your actual keyboard and pointer before relying on it.

A key press, click, scroll or movement above the controller's deadband can pause running work. Press Escape twice within 400 ms to stop. If a keyboard with Escape or a pointing device is unavailable at startup, observation can continue without monitoring. Restart after correcting permissions. Losing monitoring mid-session ends the session for safety. Monitoring alone cannot enable input injection or authorize Confirm.

## Native Wayland status (`--features wayland`)

Native Wayland support is in active development behind the `wayland` Cargo feature:

```sh
cargo install --locked --features wayland --git https://github.com/lymvista/DeskDive
```

Current native Wayland capabilities:

- **Screen capture**: Supported via `grim` on wlroots compositors (such as Sway and Hyprland) and via KWin's `org.kde.KWin.ScreenShot2` interface on KDE Plasma (with `spectacle` as a startup or runtime fallback). KDE captures each output at its native pixel resolution and reports its real scale factor.
- **KDE Plasma registration**: Run `deskdive register` once (or `deskdive register --overwrite` to update an existing entry while keeping unrelated keys) so KWin authorizes `ScreenShot2` in `~/.local/share/applications/deskdive.desktop`. `deskdive doctor` checks whether the entry is present without modifying it.
- **Read-only safety guardrail**: Native Wayland pointer/keyboard injection and native Wayland HUD rendering are not merged on `main` yet (slated for `v0.4.0`). Sessions without input support refuse desktop-mutating actions (clicks, typing, opening URLs, launching apps, and focusing windows) and allow only screen observation, annotation, waiting, and stopping.

Until native Wayland HUD and input support ship, Wayland desktops that provide XWayland continue to use XWayland by default (`deskdive doctor` reports which path is active). Pass `--session wayland` to test native Wayland capture directly.
