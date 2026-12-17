# Accessibility

> **Draft for maintainer review.** Statements marked `[MAINTAINER TO CONFIRM: ...]` need a decision or a fact only the maintainer can supply. Everything else is traced to a file in this repository, except the label fact in the reporting section, which comes from the project's GitHub label list.

DeskDive is a desktop tool that draws a small on-screen HUD and drives the mouse and keyboard under user supervision. This page says what is in the repository today for users with disabilities, what is not, and how to report a problem. It makes no conformance claim: no audit against WCAG or any other standard, and no assistive technology testing, is recorded in this repository.

## Commitment

`[MAINTAINER TO CONFIRM: a one or two sentence commitment, for example that accessibility reports are welcome and will be triaged like other bugs. No commitment is made by this draft.]`

## What DeskDive does today

- **Text labels on HUD controls and status.** `Stop`, `Resume`, `Confirm` and `Cancel` are drawn with words, and status text such as `Confirm action?` and `Paused` is written out, so these buttons and states are also named in text. See [`src/ui_copy.rs`](src/ui_copy.rs) and [`src/overlay/render.rs`](src/overlay/render.rs).
- **HUD scaling.** The HUD scales automatically from the display (`Xft.dpi` on X11, the window DPI on Windows, the backing scale factor on macOS), and `--hud-scale <FACTOR>` overrides it from `0.5` to `3.0`. `--hud-top-offset <PX>` moves it away from the top edge. See [`src/main.rs`](src/main.rs), [`src/overlay/x11.rs`](src/overlay/x11.rs), [`src/overlay/win32.rs`](src/overlay/win32.rs), [`src/overlay/macos.rs`](src/overlay/macos.rs) and [`docs/macos.md`](docs/macos.md).
- **Typed and voice input.** `deskdive run --text-only` turns off the microphone and audio playback, and `--prompt` starts a session with a typed command. Voice sessions are an alternative when a live voice profile such as Gemini Live is configured. See [`src/main.rs`](src/main.rs) and [`README.md`](README.md).
- **Plain-text terminal session.** `deskdive run` reads commands from standard input and prints status lines to standard error and model text to standard output. `quit` and `/resume` work from the terminal. See [`src/interactive.rs`](src/interactive.rs).
- **Plain-text diagnostics.** `deskdive doctor` prints `[ok]` or `[missing]` with a `Fix:` line for each check, and `deskdive doctor --json` prints the same report as JSON. Log output has ANSI color turned off. See [`src/doctor.rs`](src/doctor.rs) and [`src/main.rs`](src/main.rs).
- **Keyboard routes for stopping and cancelling.** Pressing `Escape` twice within 400 ms stops a session, and, when the HUD window has keyboard focus, a single `Escape` cancels a pending `Confirm` review or an open HUD text edit. In the HUD editor, `Enter` submits and `Escape` cancels. See [`src/control/owner.rs`](src/control/owner.rs), [`src/control/mod.rs`](src/control/mod.rs) and [`src/overlay/native.rs`](src/overlay/native.rs).
- **Static website.** The site sets `lang="en"`, gives its content images alt text, labels its main region, sections and navigation, and honors `prefers-reduced-motion` in its scroll animation. See [`site/index.html`](site/index.html) and [`site/showcase.js`](site/showcase.js).

## Known gaps

- **`Confirm` needs a pointer click.** Destructive actions require a physical click on `Confirm` in the local HUD, by design ([`CONTRIBUTING.md`](CONTRIBUTING.md), [`SECURITY.md`](SECURITY.md)). The code emits a confirmation only from a HUD click ([`src/overlay/layout.rs`](src/overlay/layout.rs)). Users who cannot use a pointer can cancel with `Escape` (with the HUD focused) but cannot confirm. `[MAINTAINER TO CONFIRM: whether an alternative that keeps the local safety gate is acceptable, and what it would be.]`
- **Starting HUD edits, `Stop` and `Resume` are clicks.** Double `Escape` and the terminal cover stopping and resuming, but a search of `src/` found no keyboard shortcut for starting a text edit in the HUD. `[MAINTAINER TO CONFIRM: whether a shortcut for starting a HUD edit is wanted, or the terminal and the prompt option are the intended keyboard route.]`
- **Fixed 10 second review timeout.** A `Confirm` review auto-cancels after 10 seconds ([`src/control/mod.rs`](src/control/mod.rs)), and the HUD shows an `Auto-cancels in Ns` countdown ([`src/ui_copy.rs`](src/ui_copy.rs)). A search of `src/` and [`deskdive.example.toml`](deskdive.example.toml) found no flag or setting to change it.
- **No assistive technology interface for the HUD.** The HUD is drawn as pixels ([`src/overlay/render.rs`](src/overlay/render.rs)), and a search of `src/` and `Cargo.toml` for accessibility APIs (AT-SPI, UI Automation, `NSAccessibility`, AccessKit) found none. No screen reader testing is recorded in this repository. `[MAINTAINER TO CONFIRM: whether any screen reader testing exists outside the repository.]`
- **No reduced motion or high contrast option for the HUD.** The HUD has an animated multi-stage display, and a search of `src/` found no reduced motion or high contrast setting. `[MAINTAINER TO CONFIRM: whether either option is planned.]`
- **No native Wayland HUD.** On native Wayland there is no on-screen overlay yet ([`src/overlay/mod.rs`](src/overlay/mod.rs)), and sessions are read-only: no `Confirm` overlay, and only observation, annotation, waiting and stopping are allowed ([`docs/wayland.md`](docs/wayland.md)). Wayland desktops with XWayland use the X11 HUD by default.
- **Not audited.** No color contrast measurement, text scaling test or assistive technology test is recorded in this repository. `[MAINTAINER TO CONFIRM: any testing that exists outside the repository.]`

## Reporting an accessibility problem

Use the channels the project already has:

- **A barrier or bug in the HUD, CLI or docs:** open a [bug report](https://github.com/lymvista/DeskDive/issues/new?template=bug_report.yml) and mention accessibility in the description. Say which assistive technology, input device, display scale or OS setting you use, and include sanitized `deskdive doctor --json` output.
- **An improvement or missing option:** open a [feature request](https://github.com/lymvista/DeskDive/issues/new?template=feature_request.yml).
- **Setup help or a question:** use [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions).
- **A security problem:** follow [`SECURITY.md`](SECURITY.md), not a public issue.

The repository's GitHub label set includes an `accessibility` label ("Barrier affecting people with disabilities"), but no issue form applies it, so a maintainer would add it when triaging. No dedicated template or private contact exists today and none is invented here. `[MAINTAINER TO CONFIRM: whether to add a dedicated accessibility issue template or a private contact for reports that should not be public.]`

## Proposed expectations for contributors

These are suggestions for the maintainer to accept, change or drop. They are not current requirements and do not change the merge bar in [`GOVERNANCE.md`](GOVERNANCE.md) or [`CONTRIBUTING.md`](CONTRIBUTING.md). `[MAINTAINER TO CONFIRM: adopt, edit or remove this section.]`

For changes to the HUD, CLI, tools and docs:

- **Keyboard operability.** Where practical, keep a keyboard route for what a user can do, and keep `Stop` reachable without a pointer. Changes to the `Confirm` gate follow the safety rules in [`CONTRIBUTING.md`](CONTRIBUTING.md) first.
- **Contrast and color.** Do not rely on color alone for state, errors or warnings. Pair color with text or a shape, and check text against its background.
- **Text scaling and DPI.** Check new HUD elements with `--hud-scale` at `0.5`, `1.0` and `3.0` and at a high DPI setting, and avoid fixed pixel sizes that ignore the scale.
- **Text alternatives and labels.** Give each new HUD or UI element a text label in [`src/ui_copy.rs`](src/ui_copy.rs), and give images in docs and the website alt text.
- **Plain-text terminal output.** Keep terminal tools readable without color, cursor movement or animation, and offer `--json` where a report is meant for tools. Keep `deskdive mcp` stdout limited to JSON-RPC.
- **Say what you checked.** In the PR, note which of the above you tested and what you could not, in the existing **Unverified** field of the PR template.
