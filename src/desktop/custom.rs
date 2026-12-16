//! An observe-only desktop wired by a TOML file: for any environment that has
//! no native backend (river, niri, a VNC or RDP session, a kiosk, a remote
//! machine) but has a command that prints a screenshot.
//!
//! It only looks. A command that exits 0 proves neither that physical input
//! would take control back, nor that a held key is released on cancel, nor that
//! the HUD is out of the capture, so there is deliberately no input here.
//!
//! Commands are argument lists, never shell strings. `{placeholders}` are
//! substituted *inside one argument*, and only the capture command has any, so
//! nothing a model says can ever reach a shell. Whoever wants a shell writes
//! `["sh", "-c", ...]` on purpose. The file is validated when loaded, with
//! errors that name the exact key, so it can be written by hand or by an AI and
//! corrected quickly.

use std::{
    fs::File,
    io::Read,
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Deserialize;

use super::*;

const DEFAULT_TIMEOUT_MS: u64 = 5_000;

/// What the capture command is asked for when no monitors command says how
/// large the desktop is. It has no placeholders then, so it is never read.
const NO_REGION: Rect = Rect {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

/// A screenshot is megabytes. A command that prints more than this is broken,
/// and holding all of it would take the session's memory with it.
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
const MAX_STDERR: u64 = 64 * 1024;

/// How long to wait for a pipe to close after its command has exited. A helper
/// that left a background child holding it open must not hang the session.
const PIPE_GRACE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomConfig {
    /// Shown by `deskdive doctor`.
    #[serde(default)]
    pub name: String,
    /// Per command. A command that overruns is killed and reported.
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    pub observe: Observe,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_MS
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observe {
    /// Prints a PNG or JPEG of the screen on stdout.
    pub capture: Vec<String>,
    /// Prints a JSON array of monitors. Without it the desktop is one monitor.
    pub monitors: Option<Vec<String>>,
    /// Prints a JSON object for the focused window, or `null`.
    pub active_window: Option<Vec<String>>,
}

enum Part {
    Literal(String),
    Variable(String),
}

/// `{name}` is a placeholder. `{{` and `}}` are literal braces.
fn parse_template(arg: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                literal.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                literal.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => return Err(format!("`{arg}` has a `{{` with no closing `}}`")),
                    }
                }
                if !literal.is_empty() {
                    parts.push(Part::Literal(std::mem::take(&mut literal)));
                }
                parts.push(Part::Variable(name));
            }
            '}' => return Err(format!("`{arg}` has a `}}` with no opening `{{`")),
            c => literal.push(c),
        }
    }
    if !literal.is_empty() {
        parts.push(Part::Literal(literal));
    }
    Ok(parts)
}

/// Only the capture command is told which region is wanted.
const CAPTURE_PLACEHOLDERS: &[&str] = &["x", "y", "width", "height"];

fn check(key: &str, argv: &[String], allowed: Option<&[&str]>) -> Result<(), String> {
    if argv.first().is_none_or(|program| program.trim().is_empty()) {
        return Err(format!(
            "{key}: the command is empty. Start with the program name, e.g. [\"grim\", \"-\"]"
        ));
    }
    // Only the capture command is a template. Everywhere else braces are just
    // characters, so a `jq '{id: .x}'` can be written as it is.
    let Some(allowed) = allowed else {
        return Ok(());
    };
    for arg in argv {
        for part in parse_template(arg).map_err(|e| format!("{key}: {e}"))? {
            let Part::Variable(name) = part else {
                continue;
            };
            if !allowed.contains(&name.as_str()) {
                let allowed = allowed
                    .iter()
                    .map(|n| format!("{{{n}}}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "{key}: unknown placeholder {{{name}}}; allowed: {allowed}. Write {{{{ and }}}} \
                     for literal braces"
                ));
            }
        }
    }
    Ok(())
}

impl CustomConfig {
    /// Parses and validates. The error is written for whoever edits the file.
    pub fn parse(text: &str) -> Result<Self, String> {
        // Older drafts of this file had an [input] table. Say why it is gone
        // rather than reporting an unknown key.
        if toml::from_str::<toml::Table>(text).is_ok_and(|table| table.contains_key("input")) {
            return Err(
                "[input] is not supported. A custom desktop can only be observed, \
                 because a command exiting successfully does not show that physical input \
                 takes control back, that held keys are released, or that the HUD stays out \
                 of the capture"
                    .into(),
            );
        }
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    pub fn load(path: &Path) -> Result<Self, DesktopError> {
        let text = std::fs::read_to_string(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => DesktopError::Unavailable(format!(
                "{} does not exist. Copy desktop.custom.example.toml and edit it",
                path.display()
            )),
            _ => DesktopError::Unavailable(format!("{}: {e}", path.display())),
        })?;
        Self::parse(&text)
            .map_err(|e| DesktopError::InvalidInput(format!("{}: {e}", path.display())))
    }

    fn validate(&self) -> Result<(), String> {
        if self.timeout_ms == 0 {
            return Err("timeout_ms: must be greater than 0".into());
        }
        let o = &self.observe;
        check("observe.capture", &o.capture, Some(CAPTURE_PLACEHOLDERS))?;
        let uses_region = o.capture.iter().any(|arg| {
            parse_template(arg)
                .is_ok_and(|parts| parts.iter().any(|p| matches!(p, Part::Variable(_))))
        });
        if uses_region && o.monitors.is_none() {
            return Err(
                "observe.capture: {x} {y} {width} {height} name a region of the desktop, \
                 which is only known when observe.monitors says how large it is. Add an \
                 observe.monitors command, or remove the placeholders"
                    .into(),
            );
        }
        for (key, argv) in [
            ("observe.monitors", &o.monitors),
            ("observe.active_window", &o.active_window),
        ] {
            if let Some(argv) = argv {
                check(key, argv, None)?;
            }
        }
        Ok(())
    }
}

/// Substitutes placeholders. Each variable fills part of exactly one argument.
fn render(argv: &[String], vars: &[(&str, String)]) -> Vec<String> {
    argv.iter()
        .map(|arg| {
            // Validated at load, so parsing cannot fail here.
            parse_template(arg)
                .unwrap_or_default()
                .into_iter()
                .map(|part| match part {
                    Part::Literal(text) => text,
                    Part::Variable(name) => vars
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default(),
                })
                .collect::<String>()
        })
        .collect()
}

/// How often a command that has not closed its pipes is checked for having
/// exited. Output wakes the wait at once, so this only bounds how long an exit
/// goes unnoticed.
const TICK: Duration = Duration::from_millis(2);

/// `fcntl`, `poll`, and `kill` for this file. The numbers and the `pollfd`
/// layout are copied from libc 0.2.191 for Linux x86_64 and aarch64 (glibc
/// and musl). Any other architecture fails to compile instead of guessing.
mod linux_sys {
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    compile_error!(
        "O_NONBLOCK and pollfd are defined only for x86_64 and aarch64; other architectures are not guessed"
    );

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    mod known {
        use std::ffi::{c_int, c_short, c_ulong};
        use std::mem::{align_of, offset_of, size_of};

        // `unix/linux_like/mod.rs`, shared by both arches.
        pub const F_GETFL: c_int = 3;
        pub const F_SETFL: c_int = 4;
        // `unix/linux_like/mod.rs`: `POLLIN: c_short = 0x1`.
        pub const POLLIN: c_short = 0x1;
        // glibc `bits/signum_generic.rs`, and the same 9 in
        // `unix/linux_like/mod.rs` for musl.
        #[cfg(test)]
        pub const SIGKILL: c_int = 9;

        // Both glibc and musl: `linux/{gnu,musl}/b64/x86_64/mod.rs`.
        #[cfg(target_arch = "x86_64")]
        pub const O_NONBLOCK: c_int = 2048;
        // Both glibc and musl: `linux/{gnu,musl}/b64/aarch64/mod.rs`.
        #[cfg(target_arch = "aarch64")]
        pub const O_NONBLOCK: c_int = 2048;

        // `linux/mod.rs`: `nfds_t = c_ulong` (u64 on these LP64 targets).
        pub type Nfds = c_ulong;

        // `unix/mod.rs` `pollfd`, `#[repr(C)]`, with no arch-specific override
        // for x86_64 or aarch64: `fd: c_int`, `events: c_short`, `revents: c_short`.
        #[repr(C)]
        pub struct PollFd {
            pub fd: c_int,
            pub events: c_short,
            // `poll` writes this. Nothing here reads it.
            #[allow(dead_code)]
            pub revents: c_short,
        }

        const _: () = {
            assert!(size_of::<PollFd>() == 8);
            assert!(align_of::<PollFd>() == 4);
            assert!(offset_of!(PollFd, fd) == 0);
            assert!(offset_of!(PollFd, events) == 4);
            assert!(offset_of!(PollFd, revents) == 6);
        };

        unsafe extern "C" {
            pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
            pub fn poll(fds: *mut PollFd, nfds: Nfds, timeout: c_int) -> c_int;
            // `unix/mod.rs`: `kill(pid: pid_t, sig: c_int)`, and `pid_t = i32`.
            #[cfg(test)]
            pub fn kill(pid: i32, sig: c_int) -> c_int;
        }
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub use known::{F_GETFL, F_SETFL, Nfds, O_NONBLOCK, POLLIN, PollFd, fcntl, poll};
    #[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub use known::{SIGKILL, kill};
}

/// The read end of one of a command's pipes, read without ever blocking: the
/// supervising thread waits on both pipes with `poll(2)`, so no thread has to
/// sit in a `read` that something else holding the pipe could keep open
/// forever. Dropping it closes the pipe, which is what lets go of it.
struct Pipe {
    file: Option<File>,
    data: Vec<u8>,
    /// Bytes kept. At most this many are held in `data`.
    limit: usize,
    /// Read and throw away what is beyond `limit`, so a chatty command is
    /// never cut off by a closed pipe. Without it the pipe is closed at the
    /// limit and `overflowed` is set, so a runaway command stops with a
    /// broken pipe.
    discard_rest: bool,
    overflowed: bool,
}

impl Pipe {
    fn new(
        end: Option<impl Into<OwnedFd>>,
        limit: u64,
        discard_rest: bool,
    ) -> std::io::Result<Self> {
        let file = end.map(|end| File::from(end.into()));
        if let Some(file) = &file {
            // SAFETY: plain `fcntl(2)` calls on a descriptor that `file` owns.
            // The flag belongs to this end's open file description only, not
            // to the command's write end.
            let flags = unsafe { linux_sys::fcntl(file.as_raw_fd(), linux_sys::F_GETFL) };
            if flags < 0
                || unsafe {
                    linux_sys::fcntl(
                        file.as_raw_fd(),
                        linux_sys::F_SETFL,
                        flags | linux_sys::O_NONBLOCK,
                    )
                } < 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(Self {
            file,
            data: Vec::new(),
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
            discard_rest,
            overflowed: false,
        })
    }

    fn is_open(&self) -> bool {
        self.file.is_some()
    }

    /// Takes what is available now, one read at a time so that a command that
    /// never stops writing cannot keep the caller from checking its deadline.
    fn fill(&mut self) {
        let Some(file) = &mut self.file else {
            return;
        };
        let mut chunk = [0u8; 64 * 1024];
        match file.read(&mut chunk) {
            Ok(0) => self.file = None,
            Ok(n) => {
                let kept = n.min(self.limit - self.data.len());
                self.data.extend_from_slice(&chunk[..kept]);
                if kept < n && !self.discard_rest {
                    self.overflowed = true;
                    self.file = None;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            // A pipe that cannot be read is as good as closed.
            Err(_) => self.file = None,
        }
    }
}

/// Sleeps until one of the pipes has something to read or has closed, or for
/// `wait`, whichever is first. Closed pipes are not watched.
fn wait_readable(pipes: [&Pipe; 2], wait: Duration) {
    let mut fds = pipes
        .iter()
        .filter_map(|pipe| pipe.file.as_ref())
        .map(|file| linux_sys::PollFd {
            fd: file.as_raw_fd(),
            events: linux_sys::POLLIN,
            revents: 0,
        })
        .collect::<Vec<_>>();
    // Rounded up, so a sub-millisecond wait is not a busy loop.
    let millis = wait.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
    // SAFETY: `fds` is a valid array of `fds.len()` entries for the call, and
    // the descriptors stay open because the pipes outlive it. With no entries
    // this is just a sleep. An interrupted wait only ends early, which the
    // caller's loop absorbs.
    unsafe { linux_sys::poll(fds.as_mut_ptr(), fds.len() as linux_sys::Nfds, millis) };
}

/// Kills the child and collects it, so it is never left running or a zombie.
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Waits for a spawned command and gathers its output, never longer than
/// `timeout`. Both pipes are drained at once from this one thread, so neither
/// can fill up and stall the command. Whatever way this returns, the child has
/// been reaped or has exited, and our ends of both pipes are closed: a
/// background process that outlives the command and holds its output or error
/// stream open is left holding nothing of ours. Cancellation does the same at
/// once, including during the grace period after the command has exited, so a
/// grandchild holding a pipe cannot keep the worker waiting that period out.
fn await_output(
    key: &str,
    program: &str,
    mut child: Child,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, DesktopError> {
    let pipes = Pipe::new(child.stdout.take(), MAX_OUTPUT, false)
        .and_then(|out| Pipe::new(child.stderr.take(), MAX_STDERR, true).map(|err| (out, err)));
    let (mut stdout, mut stderr) = match pipes {
        Ok(pipes) => pipes,
        Err(e) => {
            stop(&mut child);
            return Err(DesktopError::Backend(format!(
                "{key}: cannot read the output of `{program}`: {e}"
            )));
        }
    };
    let deadline = Instant::now() + timeout;
    // Set when the command exits: its status, and when, which starts the
    // grace period for pipes that something else still holds.
    let mut exited: Option<(ExitStatus, Instant)> = None;
    let status = loop {
        // Checked before the wait, and after the command has exited too. The
        // grace period is only for a command that finished while its
        // observation is still wanted. An abandoned one must not sit out
        // PIPE_GRACE because a grandchild still holds a pipe.
        if cancel.is_cancelled() {
            if exited.is_none() {
                stop(&mut child);
            }
            return Err(DesktopError::Cancelled);
        }
        let wait = match exited {
            None => deadline.saturating_duration_since(Instant::now()),
            Some((_, at)) => PIPE_GRACE.saturating_sub(at.elapsed()),
        };
        wait_readable([&stdout, &stderr], wait.min(TICK));
        stdout.fill();
        stderr.fill();
        // A runaway command is stopped by closing its pipe. Say it printed
        // too much, not that it was signalled.
        if stdout.overflowed {
            stop(&mut child);
            return Err(DesktopError::Backend(format!(
                "{key}: `{program}` printed more than {} MiB",
                MAX_OUTPUT >> 20
            )));
        }
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => exited = Some((status, Instant::now())),
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    stop(&mut child);
                    return Err(DesktopError::Backend(format!(
                        "{key}: `{program}` timed out after {} ms. Raise timeout_ms if it \
                         is just slow",
                        timeout.as_millis()
                    )));
                }
                Err(e) => {
                    stop(&mut child);
                    return Err(DesktopError::Backend(format!("{key}: {e}")));
                }
            }
        }
        if let Some((status, at)) = exited {
            // A successful command's stderr is not needed, so a helper
            // holding it open costs nothing. Everything else is waited for,
            // but only for the grace period.
            let done = !stdout.is_open() && (status.success() || !stderr.is_open());
            if done || at.elapsed() >= PIPE_GRACE {
                break status;
            }
        }
    };
    if !status.success() {
        // Only the start of stderr is wanted, and whatever still holds the
        // pipe open must not hide the real failure.
        let stderr = String::from_utf8_lossy(&stderr.data)
            .trim()
            .chars()
            .take(300)
            .collect::<String>();
        return Err(DesktopError::Backend(format!(
            "{key}: `{program}` {status}{}",
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        )));
    }
    // The command succeeded, so a pipe that does not close means a child it
    // started is still holding the output. What was read may be cut short,
    // so it is not used, and never passed on as an empty answer.
    if stdout.is_open() {
        return Err(DesktopError::Backend(format!(
            "{key}: `{program}` exited but a background process still holds its output \
             open. Start background helpers with their output redirected \
             (`>/dev/null 2>&1`) or detach them, so the command ends when it is done"
        )));
    }
    Ok(stdout.data)
}

/// Clones share the desktop's history and the file's settings, and nothing
/// else. What an observation has measured lives in the driver it runs on, so
/// two observations, one of them abandoned, can never read each other's.
pub struct CustomDesktop {
    core: Arc<DesktopCore>,
    config: Arc<CustomConfig>,
    observing: Mutex<Observing>,
    /// Cancelled when the observation this driver runs is abandoned.
    cancel: CancellationToken,
}

impl Clone for CustomDesktop {
    fn clone(&self) -> Self {
        Self {
            core: self.core.clone(),
            config: self.config.clone(),
            observing: Mutex::default(),
            cancel: self.cancel.clone(),
        }
    }
}

/// Where the driver is in `driver::observe()`, which calls `monitors()`,
/// `capture()`, `active_window()` and `monitors()` again, in that order. The
/// first `monitors()` and `capture()` must agree on one snapshot of the
/// desktop, so what the first one measured is kept for the second. The last
/// call is the driver's own check that nothing moved, and is answered afresh.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    /// Nothing in flight. The next `monitors()` starts an observation, and a
    /// `capture()` called on its own measures for itself.
    #[default]
    Idle,
    /// `monitors()` ran. `capture()` is next and uses its snapshot.
    Started,
    /// `capture()` ran. `active_window()` is next.
    Captured,
    /// `active_window()` ran. The closing `monitors()` is next.
    Verifying,
}

#[derive(Default)]
struct Observing {
    phase: Phase,
    /// The validated monitors this observation started from.
    monitors: Vec<MonitorInfo>,
    /// Without a monitors command: the screenshot that measured the desktop,
    /// handed to `capture()` so the command runs once and the frame is the
    /// one the bounds came from.
    frame: Option<RgbaImage>,
}

impl CustomDesktop {
    pub fn new(config: CustomConfig) -> Result<Self, DesktopError> {
        config.validate().map_err(DesktopError::InvalidInput)?;
        Ok(Self {
            core: Arc::default(),
            config: Arc::new(config),
            observing: Mutex::default(),
            cancel: CancellationToken::new(),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, DesktopError> {
        Self::new(CustomConfig::load(path)?)
    }

    pub fn config(&self) -> &CustomConfig {
        &self.config
    }

    /// Runs one configured command to completion, never longer than the file's
    /// `timeout_ms`. On timeout the child is killed and reaped.
    fn run(&self, key: &str, args: &[String]) -> Result<Vec<u8>, DesktopError> {
        let program = &args[0];
        // Nothing is started for an observation that was abandoned.
        if self.cancel.is_cancelled() {
            return Err(DesktopError::Cancelled);
        }
        let child = Command::new(program)
            .args(&args[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => DesktopError::Unavailable(format!(
                    "{key}: `{program}` is not installed or not on PATH"
                )),
                _ => DesktopError::Backend(format!("{key}: cannot start `{program}`: {e}")),
            })?;
        await_output(
            key,
            program,
            child,
            Duration::from_millis(self.config.timeout_ms),
            &self.cancel,
        )
    }

    /// Runs `observe.monitors` and checks the answer. Every problem names the
    /// key, including a duplicate id, a bad `scale_factor` or a desktop too
    /// large to measure, which the coordinate mapper rejects.
    fn listed_monitors(&self, argv: &[String]) -> Result<Vec<MonitorInfo>, DesktopError> {
        let output = self.run("observe.monitors", argv)?;
        let mut monitors: Vec<MonitorInfo> =
            serde_json::from_slice(&output).map_err(|e| json_error("observe.monitors", e))?;
        if monitors.is_empty()
            || monitors
                .iter()
                .any(|m| m.bounds.width == 0 || m.bounds.height == 0)
        {
            return Err(DesktopError::Backend(
                "observe.monitors: must list at least one monitor with a non-zero size".into(),
            ));
        }
        if !monitors.iter().any(|m| m.primary) {
            monitors[0].primary = true;
        }
        CoordinateMapper::new(monitors.clone()).map_err(|e| {
            DesktopError::Backend(format!(
                "observe.monitors: {}",
                match &e {
                    DesktopError::InvalidInput(why) | DesktopError::Backend(why) => why.clone(),
                    other => other.to_string(),
                }
            ))
        })?;
        Ok(monitors)
    }

    /// `started` is what `monitors()` measured for this observation, if
    /// `capture()` was called as its second step.
    fn capture_from(
        &self,
        bounds: Rect,
        started: Option<(Vec<MonitorInfo>, Option<RgbaImage>)>,
    ) -> Result<RgbaImage, DesktopError> {
        let Some(argv) = &self.config.observe.monitors else {
            // One monitor of unknown size: the frame is whatever the command
            // prints, the one `monitors()` already took if there is one.
            let image = match started {
                Some((_, Some(frame))) => frame,
                _ => self.screenshot(bounds)?,
            };
            let mut state = self.observing.lock().unwrap();
            state.monitors = vec![single_monitor(&image)];
            return Ok(image);
        };
        // The monitors of the observation, asked for once. A second query here
        // could disagree with the driver's checks on either side of it.
        let monitors = match started {
            Some((monitors, _)) => monitors,
            None => self.listed_monitors(argv)?,
        };
        let image = self.screenshot(bounds)?;
        let wanted = (bounds.width, bounds.height);
        if image.dimensions() == wanted {
            return Ok(image);
        }
        // A command that always prints the whole desktop can serve any monitor.
        let whole = CoordinateMapper::new(monitors)
            .and_then(|mapper| mapper.bounds(None))
            .map_err(|e| DesktopError::Backend(format!("observe.monitors: {e}")))?;
        let offset = |monitor: i32, desktop: i32| {
            u32::try_from(i64::from(monitor) - i64::from(desktop)).ok()
        };
        if image.dimensions() == (whole.width, whole.height)
            && let (Some(dx), Some(dy)) = (offset(bounds.x, whole.x), offset(bounds.y, whole.y))
            && u64::from(dx) + u64::from(bounds.width) <= u64::from(whole.width)
            && u64::from(dy) + u64::from(bounds.height) <= u64::from(whole.height)
        {
            return Ok(
                image::imageops::crop_imm(&image, dx, dy, bounds.width, bounds.height).to_image(),
            );
        }
        Err(DesktopError::Backend(format!(
            "observe.capture printed a {}x{} image, but {}x{} was requested and the whole \
             desktop is {}x{}. Print either the requested region ({{x}} {{y}} {{width}} \
             {{height}}) or the whole desktop",
            image.width(),
            image.height(),
            wanted.0,
            wanted.1,
            whole.width,
            whole.height
        )))
    }

    fn read_active_window(&self) -> Result<Option<WindowInfo>, DesktopError> {
        let Some(argv) = &self.config.observe.active_window else {
            return Ok(None);
        };
        let output = self.run("observe.active_window", argv)?;
        if is_nothing(&output) {
            return Ok(None);
        }
        serde_json::from_slice(&output)
            .map(Some)
            .map_err(|e| json_error("observe.active_window", e))
    }

    fn screenshot(&self, bounds: Rect) -> Result<RgbaImage, DesktopError> {
        let vars = [
            ("x", bounds.x.to_string()),
            ("y", bounds.y.to_string()),
            ("width", bounds.width.to_string()),
            ("height", bounds.height.to_string()),
        ];
        let args = render(&self.config.observe.capture, &vars);
        let bytes = self.run("observe.capture", &args)?;
        image::load_from_memory(&bytes)
            .map(|image| image.into_rgba8())
            .map_err(|e| {
                DesktopError::Backend(format!(
                    "observe.capture must print a PNG or JPEG on stdout ({} bytes, {e})",
                    bytes.len()
                ))
            })
    }
}

fn single_monitor(image: &RgbaImage) -> MonitorInfo {
    MonitorInfo {
        id: "custom".into(),
        bounds: Rect {
            x: 0,
            y: 0,
            width: image.width(),
            height: image.height(),
        },
        scale_factor: 1.0,
        primary: true,
    }
}

fn json_error(key: &str, e: serde_json::Error) -> DesktopError {
    DesktopError::Backend(format!("{key} printed JSON that does not fit: {e}"))
}

/// No window: nothing printed, or JSON that is `null` or an empty object, in
/// any spacing (`{}`, `{ }`, `{\n}` from a pretty-printing jq).
fn is_nothing(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    text.is_empty()
        || match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Null) => true,
            Ok(serde_json::Value::Object(fields)) => fields.is_empty(),
            _ => false,
        }
}

fn observe_only() -> DesktopError {
    DesktopError::Unavailable(
        "a custom desktop can only be observed. It has no input control".into(),
    )
}

impl Driver for CustomDesktop {
    fn core(&self) -> &DesktopCore {
        &self.core
    }

    fn for_observation(&self, cancel: CancellationToken) -> Self {
        Self {
            cancel,
            ..self.clone()
        }
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        // The closing call of an observation only checks that nothing moved.
        let verifying = {
            let mut state = self.observing.lock().unwrap();
            std::mem::replace(&mut state.phase, Phase::Idle) == Phase::Verifying
        };
        let Some(argv) = &self.config.observe.monitors else {
            if verifying {
                return Ok(self.observing.lock().unwrap().monitors.clone());
            }
            // One monitor, as large as this very screenshot. `capture()` is
            // handed the same picture, so the bounds and the frame always agree
            // even when the screen changes size between observations.
            let image = self.screenshot(NO_REGION)?;
            let monitors = vec![single_monitor(&image)];
            let mut state = self.observing.lock().unwrap();
            state.phase = Phase::Started;
            state.monitors = monitors.clone();
            state.frame = Some(image);
            return Ok(monitors);
        };
        let monitors = self.listed_monitors(argv)?;
        let mut state = self.observing.lock().unwrap();
        if verifying {
            // The closing check. A layout that moved while the screenshot was
            // taken is reported here, naming the key, rather than as a
            // geometry mismatch further on.
            if state.monitors != monitors {
                return Err(DesktopError::Backend(
                    "observe.monitors: the layout changed while the desktop was being \
                     captured. Try again once the monitors are stable"
                        .into(),
                ));
            }
        } else {
            state.phase = Phase::Started;
            state.monitors = monitors.clone();
            state.frame = None;
        }
        Ok(monitors)
    }

    fn capture(&self, bounds: Rect) -> Result<RgbaImage, DesktopError> {
        let started = {
            let mut state = self.observing.lock().unwrap();
            (std::mem::replace(&mut state.phase, Phase::Idle) == Phase::Started)
                .then(|| (state.monitors.clone(), state.frame.take()))
        };
        let begun = started.is_some();
        let image = self.capture_from(bounds, started)?;
        if begun {
            self.observing.lock().unwrap().phase = Phase::Captured;
        }
        Ok(image)
    }

    fn active_window(&self) -> Result<Option<WindowInfo>, DesktopError> {
        let result = self.read_active_window();
        let mut state = self.observing.lock().unwrap();
        if state.phase == Phase::Captured {
            state.phase = if result.is_ok() {
                Phase::Verifying
            } else {
                Phase::Idle
            };
        }
        result
    }

    fn pointer(&self) -> Result<Option<(i32, i32, bool, bool)>, DesktopError> {
        Ok(None)
    }
    fn move_to(&self, _: i32, _: i32) -> Result<(), DesktopError> {
        Err(observe_only())
    }
    fn button(&self, _: MouseButton, _: bool) -> Result<(), DesktopError> {
        Err(observe_only())
    }
    fn wheel(&self, _: i32) -> Result<(), DesktopError> {
        Err(observe_only())
    }
    fn key(&self, _: &str, _: bool) -> Result<(), DesktopError> {
        Err(observe_only())
    }
    async fn type_text(&self, _: &str) -> Result<(), DesktopError> {
        Err(observe_only())
    }
    fn input_events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        // Nothing is monitored and nothing can fail, so the stream stays quiet.
        // An error here would end the whole session, observation included.
        Box::pin(futures::stream::pending())
    }
    fn caps(&self) -> Capabilities {
        Capabilities {
            capture: true,
            ..Capabilities::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use futures::{FutureExt, StreamExt};
    use image::{Rgba, RgbaImage};

    use super::*;

    fn config(text: &str) -> Result<CustomConfig, String> {
        CustomConfig::parse(text)
    }

    fn argv(parts: &[&str]) -> String {
        format!(
            "[{}]",
            parts
                .iter()
                .map(|p| format!("{p:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    /// A desktop whose commands print files in a scratch directory.
    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self, name: &str) -> String {
            self.dir.path().join(name).to_str().unwrap().into()
        }

        fn png(&self, name: &str, width: u32, height: u32) {
            RgbaImage::from_pixel(width, height, Rgba([10, 20, 30, 255]))
                .save(self.dir.path().join(name))
                .unwrap();
        }

        fn text(&self, name: &str, text: &str) {
            std::fs::write(self.dir.path().join(name), text).unwrap();
        }

        fn desktop(&self, observe: &str) -> CustomDesktop {
            CustomDesktop::new(config(&format!("timeout_ms = 5000\n[observe]\n{observe}")).unwrap())
                .unwrap()
        }
    }

    /// Whether a process (or an unreaped zombie of it) still has this pid.
    fn exists(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the pid can be signalled.
        unsafe { super::linux_sys::kill(pid, 0) == 0 }
    }

    /// The helper processes a test script recorded in a file, one pid per
    /// line. They are killed by pid, never found by name, and also when an
    /// assertion fails before the test gets to clean up.
    struct Helpers(String);

    impl Helpers {
        fn new(pid_file: String) -> Self {
            Self(pid_file)
        }

        fn pids(&self) -> Vec<i32> {
            std::fs::read_to_string(&self.0)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.trim().parse::<i32>().ok())
                // Never 0 or 1, which would signal a whole group or init.
                .filter(|&pid| pid > 1)
                .collect()
        }

        fn kill(&self) {
            for pid in self.pids() {
                // SAFETY: plain `kill(2)` on a pid the script recorded.
                unsafe { super::linux_sys::kill(pid, super::linux_sys::SIGKILL) };
            }
        }
    }

    impl Drop for Helpers {
        fn drop(&mut self) {
            self.kill();
        }
    }

    #[test]
    fn a_minimal_file_needs_only_a_capture_command() {
        let c = config(&format!("[observe]\ncapture = {}", argv(&["grim", "-"]))).unwrap();
        assert_eq!(c.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert!(c.observe.monitors.is_none() && c.observe.active_window.is_none());
        assert!(config("[observe]\n").unwrap_err().contains("capture"));
        assert!(config("").is_err());
    }

    #[test]
    fn errors_name_the_key_and_the_fix() {
        for (text, wanted) in [
            (
                "[observe]\ncapture = []",
                "observe.capture: the command is empty",
            ),
            (
                "[observe]\ncapture = [\"\"]",
                "observe.capture: the command is empty",
            ),
            (
                "[observe]\ncapture = [\"grim\", \"{nope}\"]",
                "unknown placeholder {nope}; allowed: {x}, {y}, {width}, {height}",
            ),
            (
                "[observe]\ncapture = [\"a\"]\nmonitors = []",
                "observe.monitors: the command is empty",
            ),
            (
                "[observe]\ncapture = [\"grim\", \"{width}\"]",
                "observe.capture: {x} {y} {width} {height} name a region",
            ),
            ("[observe]\ncapture = [\"a\", \"{x\"]", "no closing"),
            ("[observe]\ncapture = [\"a\", \"x}\"]", "no opening"),
            ("timeout_ms = 0\n[observe]\ncapture = [\"a\"]", "timeout_ms"),
            ("[observe]\ncapture = [\"a\"]\nstate = [\"s\"]", "state"),
            ("surprise = 1\n[observe]\ncapture = [\"a\"]", "surprise"),
        ] {
            let error = config(text).unwrap_err();
            assert!(error.contains(wanted), "{text:?} -> {error}");
        }
    }

    #[test]
    fn input_commands_are_refused_with_the_reason() {
        let error =
            config("[observe]\ncapture = [\"a\"]\n[input]\nmove = [\"m\", \"{x}\", \"{y}\"]")
                .unwrap_err();
        assert!(
            error.contains("[input] is not supported") && error.contains("observed"),
            "{error}"
        );
    }

    #[test]
    fn placeholders_fill_one_argument_and_braces_can_be_literal() {
        let vars = [("x", "10".to_string()), ("width", "800".to_string())];
        let args = render(
            &["tool".into(), "{x},{width}".into(), "{{\"k\": {x}}}".into()],
            &vars,
        );
        assert_eq!(args, ["tool", "10,800", "{\"k\": 10}"]);
        // A value with spaces or quotes stays inside its argument.
        let args = render(
            &["t".into(), "{x}".into()],
            &[("x", "a b; rm -rf /".into())],
        );
        assert_eq!(args, ["t", "a b; rm -rf /"]);
    }

    #[test]
    fn capture_returns_what_the_command_prints_and_follows_its_size() {
        let f = Fixture::new();
        f.png("screen.png", 64, 32);
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&["cat", &f.path("screen.png")])
        ));
        let monitors = d.monitors().unwrap();
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].id, "custom");
        assert_eq!(
            (monitors[0].bounds.width, monitors[0].bounds.height),
            (64, 32)
        );
        let frame = d.capture(monitors[0].bounds).unwrap();
        assert_eq!(frame.dimensions(), (64, 32));
        assert_eq!(frame.get_pixel(0, 0).0, [10, 20, 30, 255]);
        // The screen changes size: the monitor follows.
        f.png("screen.png", 80, 40);
        d.capture(monitors[0].bounds).unwrap();
        assert_eq!(
            (
                d.monitors().unwrap()[0].bounds.width,
                d.monitors().unwrap()[0].bounds.height
            ),
            (80, 40)
        );
    }

    #[test]
    fn monitors_come_from_their_command_and_a_whole_desktop_capture_is_cropped() {
        let f = Fixture::new();
        f.png("whole.png", 300, 100);
        f.text(
            "monitors.json",
            r#"[{"id":"A","bounds":{"x":0,"y":0,"width":100,"height":100},"scale_factor":1.0,"primary":false},
                {"id":"B","bounds":{"x":100,"y":0,"width":200,"height":100},"scale_factor":2.0,"primary":false}]"#,
        );
        let d = f.desktop(&format!(
            "capture = {}\nmonitors = {}",
            argv(&["cat", &f.path("whole.png")]),
            argv(&["cat", &f.path("monitors.json")])
        ));
        let monitors = d.monitors().unwrap();
        assert_eq!(monitors.len(), 2);
        // Nobody was marked primary, so the first is.
        assert!(monitors[0].primary && !monitors[1].primary);
        let b = d.capture(monitors[1].bounds).unwrap();
        assert_eq!(b.dimensions(), (200, 100));
        // An image that is neither the region nor the whole desktop is an error
        // that says what to print instead.
        f.png("whole.png", 123, 45);
        let error = d.capture(monitors[1].bounds).unwrap_err().to_string();
        assert!(
            error.contains("123x45") && error.contains("{width}"),
            "{error}"
        );
    }

    #[test]
    fn broken_monitors_and_images_are_reported_not_guessed() {
        let f = Fixture::new();
        f.text("not-an-image", "hello");
        f.text("empty.json", "[]");
        f.text("zero.json", r#"[{"id":"A","bounds":{"x":0,"y":0,"width":0,"height":5},"scale_factor":1.0,"primary":true}]"#);
        f.text("junk.json", "{");
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&["cat", &f.path("not-an-image")])
        ));
        let error = d.monitors().unwrap_err().to_string();
        assert!(error.contains("PNG or JPEG"), "{error}");
        for file in ["empty.json", "zero.json", "junk.json"] {
            let d = f.desktop(&format!(
                "capture = [\"true\"]\nmonitors = {}",
                argv(&["cat", &f.path(file)])
            ));
            assert!(d.monitors().is_err(), "{file}");
        }
    }

    #[test]
    fn the_focused_window_is_optional_and_may_be_absent() {
        let f = Fixture::new();
        f.text(
            "window.json",
            r#"{"id":"0x1","title":"Notes","app":"obsidian","bounds":{"x":1,"y":2,"width":3,"height":4}}"#,
        );
        let d = f.desktop(&format!(
            "capture = [\"true\"]\nactive_window = {}",
            argv(&["cat", &f.path("window.json")])
        ));
        let window = d.active_window().unwrap().unwrap();
        assert_eq!(
            (window.title.as_str(), window.app.as_deref()),
            ("Notes", Some("obsidian"))
        );
        for nothing in ["null", "{}", "", "  \n"] {
            f.text("window.json", nothing);
            assert_eq!(d.active_window().unwrap(), None, "{nothing:?}");
        }
        f.text("window.json", "[1]");
        assert!(d.active_window().is_err());
        // Not configured: no window, no command run.
        assert_eq!(
            f.desktop("capture = [\"true\"]").active_window().unwrap(),
            None
        );
    }

    #[test]
    fn the_capture_command_is_told_which_region_is_wanted() {
        let f = Fixture::new();
        f.png("whole.png", 300, 100);
        f.text(
            "monitors.json",
            r#"[{"id":"A","bounds":{"x":0,"y":0,"width":100,"height":100},"scale_factor":1.0,"primary":true},
                {"id":"B","bounds":{"x":100,"y":0,"width":200,"height":100},"scale_factor":1.0,"primary":false}]"#,
        );
        let d = f.desktop(&format!(
            "capture = {}\nmonitors = {}",
            argv(&[
                "sh",
                "-c",
                &format!(
                    "echo \"$0\" > {}; cat {}",
                    f.path("asked"),
                    f.path("whole.png")
                ),
                "{x},{y} {width}x{height}"
            ]),
            argv(&["cat", &f.path("monitors.json")])
        ));
        let b = d.monitors().unwrap()[1].bounds;
        d.capture(b).unwrap();
        assert_eq!(
            std::fs::read_to_string(f.path("asked")).unwrap().trim(),
            "100,0 200x100"
        );
    }

    #[test]
    fn a_command_that_prints_without_end_is_stopped_at_a_limit() {
        let f = Fixture::new();
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&["sh", "-c", "head -c 70000000 /dev/zero"])
        ));
        let error = d.monitors().unwrap_err().to_string();
        assert!(error.contains("printed more than 64 MiB"), "{error}");
    }

    #[test]
    fn the_shipped_example_and_its_second_recipe_are_valid() {
        let example = include_str!("../../desktop.custom.example.toml");
        let c = config(example).unwrap();
        assert_eq!(c.observe.capture, ["grim", "-"]);
        assert!(c.observe.monitors.is_none() && c.observe.active_window.is_some());
        // The second recipe is a commented pair of lines meant to replace the first.
        let second: String = example
            .lines()
            .filter(|l| !l.starts_with("capture = [") && !l.contains("my-monitors-script"))
            .map(|l| {
                l.strip_prefix("# capture  = ")
                    .map(|rest| format!("capture = {rest}"))
                    .or_else(|| {
                        l.strip_prefix("# monitors = ")
                            .map(|rest| format!("monitors = {rest}"))
                    })
                    .unwrap_or_else(|| l.to_string())
            })
            .collect::<Vec<_>>()
            .join("\n");
        let c = config(&second).unwrap();
        assert_eq!(c.observe.capture, ["grim", "-o", "DP-4", "-"]);
        assert!(c.observe.monitors.is_some());
    }

    #[test]
    fn a_failure_is_reported_even_if_a_helper_holds_stderr_open() {
        let f = Fixture::new();
        // The explanation is written by a helper, after the command has exited,
        // while another helper keeps stderr open for good.
        let script = r#"sleep 30 >/dev/null & echo $! > "$0"
            (sleep 0.1; echo boom >&2) >/dev/null &
            exit 3"#;
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&["sh", "-c", script, &f.path("helper.pid")])
        ));
        let helpers = Helpers::new(f.path("helper.pid"));
        let started = Instant::now();
        let error = d.monitors().unwrap_err().to_string();
        let elapsed = started.elapsed();
        helpers.kill();
        assert!(
            error.contains("boom") && error.contains("exit status: 3"),
            "{error}"
        );
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn braces_are_plain_characters_outside_the_capture_command() {
        let f = Fixture::new();
        let d = f.desktop(&format!(
            "capture = [\"true\"]\nactive_window = {}",
            argv(&["printf", "%s", r#"{"id":"w","title":"{x} {{y}}"}"#])
        ));
        assert_eq!(d.active_window().unwrap().unwrap().title, "{x} {{y}}");
    }

    #[test]
    fn a_command_that_never_answers_is_killed_and_reaped() {
        let f = Fixture::new();
        // `exec` makes the recorded pid the sleeper's own, so exactly this
        // process can be checked, with no search of the process table.
        let script = r#"echo $$ > "$0.tmp" && mv "$0.tmp" "$0"; exec sleep 61.25"#;
        let d = CustomDesktop::new(
            config(&format!(
                "timeout_ms = 500\n[observe]\ncapture = {}",
                argv(&["sh", "-c", script, &f.path("helper.pid")])
            ))
            .unwrap(),
        )
        .unwrap();
        let helpers = Helpers::new(f.path("helper.pid"));
        let started = Instant::now();
        let result = d.capture(Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        });
        let elapsed = started.elapsed();
        // Read before cleaning up: `run` has already reaped the child, so it
        // must be gone right now, not eventually.
        let alive = helpers
            .pids()
            .iter()
            .map(|&pid| exists(pid))
            .collect::<Vec<_>>();
        helpers.kill();
        let error = result.unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        assert_eq!(alive, [false], "the child must not outlive the timeout");
    }

    #[test]
    fn failures_say_which_command_and_why() {
        let f = Fixture::new();
        let missing = f.desktop("capture = [\"deskdive-no-such-tool\"]");
        let error = missing.monitors().unwrap_err();
        assert!(
            matches!(&error, DesktopError::Unavailable(m) if m.contains("not installed")),
            "{error}"
        );
        let failing = f.desktop(&format!(
            "capture = {}",
            argv(&["sh", "-c", "echo 'no display' >&2; exit 3"])
        ));
        let error = failing.monitors().unwrap_err().to_string();
        assert!(
            error.contains("observe.capture") && error.contains("no display"),
            "{error}"
        );
    }

    #[test]
    fn large_output_does_not_deadlock_the_pipe() {
        let f = Fixture::new();
        // Noise does not compress, so the file is far larger than a pipe buffer.
        let mut seed = 0x2545_f491_u32;
        RgbaImage::from_fn(600, 400, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            Rgba(seed.to_be_bytes())
        })
        .save(f.path("big.png"))
        .unwrap();
        let d = f.desktop(&format!("capture = {}", argv(&["cat", &f.path("big.png")])));
        assert!(std::fs::metadata(f.path("big.png")).unwrap().len() > 65_536);
        assert_eq!(d.monitors().unwrap()[0].bounds.width, 600);
    }

    #[tokio::test]
    async fn an_observation_carries_the_monitor_frame_and_window() {
        let f = Fixture::new();
        f.png("screen.png", 120, 60);
        f.text("window.json", r#"{"id":"w","title":"T"}"#);
        let d = f.desktop(&format!(
            "capture = {}\nactive_window = {}",
            argv(&["cat", &f.path("screen.png")]),
            argv(&["cat", &f.path("window.json")])
        ));
        // The first call learns the size, as with any command-only desktop.
        let o = d
            .observe(CaptureRequest {
                monitor_id: None,
                max_size: Some((60, 60)),
            })
            .await
            .unwrap();
        assert_eq!(o.frame.dimensions(), (60, 30));
        assert_eq!(
            o.bounds,
            Rect {
                x: 0,
                y: 0,
                width: 120,
                height: 60
            }
        );
        assert_eq!(o.active_window.unwrap().title, "T");
        assert!(o.pointer.is_none());
    }

    #[tokio::test]
    async fn it_claims_observation_only_and_ends_cleanly_without_input() {
        let f = Fixture::new();
        let d = f.desktop("capture = [\"true\"]");
        let caps = d.capabilities();
        assert!(caps.capture);
        assert!(
            !caps.input_injection && !caps.physical_input_monitoring && !caps.capture_exclusion
        );
        // No input events, and no error that would end the session.
        assert!(d.events().next().now_or_never().is_none());
        // A real observation first, so that the refusal is what stops the input
        // and not an unknown observation id or an unreadable screen.
        f.png("screen.png", 20, 10);
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&["cat", &f.path("screen.png")])
        ));
        let id = d.observe(request(None)).await.unwrap().observation_id;
        for primitive in [
            Primitive::Text("hi".into()),
            Primitive::Key {
                chord: vec!["a".into()],
            },
        ] {
            let error = d
                .apply(id, primitive, CancellationToken::new())
                .await
                .expect_err("a custom desktop has no input");
            assert!(
                matches!(&error, DesktopError::Unavailable(m) if m.contains("can only be observed")),
                "{error:?}"
            );
        }
    }

    fn lines(path: &str) -> usize {
        std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
    }

    fn whole_png(f: &Fixture) {
        // Red in the left 100 columns, blue in the rest: where a crop started
        // shows in its first pixel.
        RgbaImage::from_fn(300, 100, |x, _| {
            if x < 100 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 255])
            }
        })
        .save(f.path("whole.png"))
        .unwrap();
    }

    const LAYOUT_A: &str = r#"[{"id":"A","bounds":{"x":0,"y":0,"width":100,"height":100},"scale_factor":1.0,"primary":true},
        {"id":"B","bounds":{"x":100,"y":0,"width":200,"height":100},"scale_factor":1.0,"primary":false}]"#;
    /// The same desktop after everything slid 100 pixels to the right.
    const LAYOUT_SHIFTED: &str = r#"[{"id":"A","bounds":{"x":100,"y":0,"width":100,"height":100},"scale_factor":1.0,"primary":true},
        {"id":"B","bounds":{"x":200,"y":0,"width":200,"height":100},"scale_factor":1.0,"primary":false}]"#;

    fn request(monitor_id: Option<&str>) -> CaptureRequest {
        CaptureRequest {
            monitor_id: monitor_id.map(Into::into),
            max_size: None,
        }
    }

    #[tokio::test]
    async fn the_first_observation_runs_the_capture_command_once() {
        let f = Fixture::new();
        f.png("screen.png", 64, 32);
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&[
                "sh",
                "-c",
                &format!("echo x >> {}; cat {}", f.path("runs"), f.path("screen.png"))
            ])
        ));
        let o = d.observe(request(None)).await.unwrap();
        assert_eq!(o.frame.dimensions(), (64, 32));
        assert_eq!(lines(&f.path("runs")), 1);
        // Each later observation is one more run, not two.
        d.observe(request(None)).await.unwrap();
        assert_eq!(lines(&f.path("runs")), 2);
    }

    #[tokio::test]
    async fn a_screen_that_changes_size_is_still_observed() {
        let f = Fixture::new();
        f.png("screen.png", 64, 32);
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&["cat", &f.path("screen.png")])
        ));
        let o = d.observe(request(None)).await.unwrap();
        assert_eq!(o.frame.dimensions(), (64, 32));
        f.png("screen.png", 80, 40);
        let o = d.observe(request(None)).await.unwrap();
        assert_eq!(o.frame.dimensions(), (80, 40));
        assert_eq!((o.bounds.width, o.bounds.height), (80, 40));
        assert_eq!(
            (o.monitors[0].bounds.width, o.monitors[0].bounds.height),
            (80, 40)
        );
        // And back again.
        f.png("screen.png", 64, 32);
        assert_eq!(
            d.observe(request(None)).await.unwrap().frame.dimensions(),
            (64, 32)
        );
    }

    /// Prints `first` the first time it runs, `later` every time after.
    fn changing_monitors(f: &Fixture, first: &str, later: &str) -> String {
        f.text("first.json", first);
        f.text("later.json", later);
        argv(&[
            "sh",
            "-c",
            &format!(
                "n=$(cat {c} 2>/dev/null | wc -l); echo x >> {c}; \
                 if [ \"$n\" -eq 0 ]; then cat {a}; else cat {b}; fi",
                c = f.path("monitor-runs"),
                a = f.path("first.json"),
                b = f.path("later.json"),
            ),
        ])
    }

    #[test]
    fn cropping_a_whole_desktop_uses_the_monitors_it_started_from() {
        let f = Fixture::new();
        whole_png(&f);
        let d = f.desktop(&format!(
            "capture = {}\nmonitors = {}",
            argv(&["cat", &f.path("whole.png")]),
            changing_monitors(&f, LAYOUT_A, LAYOUT_SHIFTED)
        ));
        let monitors = d.monitors().unwrap();
        let b = d.capture(monitors[1].bounds).unwrap();
        assert_eq!(b.dimensions(), (200, 100));
        // B starts at 100, where the blue is. The shifted layout would start
        // the crop in the red.
        assert_eq!(b.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(lines(&f.path("monitor-runs")), 1);
    }

    #[tokio::test]
    async fn a_layout_that_shifts_during_an_observation_is_never_cropped_with_the_wrong_origin() {
        let f = Fixture::new();
        whole_png(&f);
        // It shifts for one query only, so a second query in the middle would
        // see the shift and the last one would see it gone again.
        f.text("a.json", LAYOUT_A);
        f.text("s.json", LAYOUT_SHIFTED);
        let script = format!(
            "n=$(cat {c} 2>/dev/null | wc -l); echo x >> {c}; \
             if [ \"$n\" -eq 1 ]; then cat {s}; else cat {a}; fi",
            c = f.path("monitor-runs"),
            a = f.path("a.json"),
            s = f.path("s.json"),
        );
        let d = f.desktop(&format!(
            "capture = {}\nmonitors = {}",
            argv(&["cat", &f.path("whole.png")]),
            argv(&["sh", "-c", &script])
        ));
        let result = d.observe(request(Some("B"))).await;
        // The first query and the closing check disagree, and the crop in
        // between did not ask a third time.
        let error = result.expect_err("a shifted layout must fail the observation");
        assert!(
            error
                .to_string()
                .contains("observe.monitors: the layout changed"),
            "{error}"
        );
        assert_eq!(lines(&f.path("monitor-runs")), 2);
        // A steady layout observes fine, with two queries per observation.
        let o = d.observe(request(Some("B"))).await.unwrap();
        assert_eq!(o.frame.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(lines(&f.path("monitor-runs")), 4);
    }

    #[test]
    fn a_desktop_too_large_to_measure_is_an_error_naming_the_key() {
        let f = Fixture::new();
        f.png("screen.png", 10, 10);
        f.text(
            "huge.json",
            r#"[{"id":"A","bounds":{"x":-2147483648,"y":0,"width":100,"height":10},"scale_factor":1.0,"primary":true},
                {"id":"B","bounds":{"x":2147483647,"y":0,"width":4294967295,"height":10},"scale_factor":1.0,"primary":false}]"#,
        );
        let d = f.desktop(&format!(
            "capture = {}\nmonitors = {}",
            argv(&["cat", &f.path("screen.png")]),
            argv(&["cat", &f.path("huge.json")])
        ));
        let error = d.monitors().unwrap_err().to_string();
        assert!(error.contains("observe.monitors:"), "{error}");
        // Asked to crop anyway, it is the same error and not a wrapped size.
        let error = d
            .capture(Rect {
                x: 0,
                y: 0,
                width: 5,
                height: 5,
            })
            .unwrap_err()
            .to_string();
        assert!(error.contains("observe.monitors:"), "{error}");
    }

    /// Runs `script` as the observe.active_window command, with a background
    /// sleeper that outlives it holding the output open. The sleeper is killed
    /// before anything is asserted.
    fn with_lingering_child(f: &Fixture, script: &str) -> Result<Option<WindowInfo>, DesktopError> {
        let d = f.desktop(&format!(
            "capture = [\"true\"]\nactive_window = {}",
            argv(&["sh", "-c", script, "sh", &f.path("sleeper")])
        ));
        let helpers = Helpers::new(f.path("sleeper"));
        let started = Instant::now();
        let result = d.active_window();
        let elapsed = started.elapsed();
        helpers.kill();
        assert!(elapsed < Duration::from_secs(2));
        result
    }

    #[test]
    fn output_held_open_by_a_background_process_is_an_error_not_empty_success() {
        let f = Fixture::new();
        let error = with_lingering_child(
            &f,
            r#"printf '{"id":"w","title":"T"}'; sleep 30 & echo $! > "$1"; exit 0"#,
        )
        .expect_err("it must not become `no window`");
        let message = error.to_string();
        assert!(
            message.contains("observe.active_window")
                && message.contains("background process")
                && message.contains("holds its output open"),
            "{message}"
        );
        // The same for a screenshot: not a misleading `0 bytes`.
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&[
                "sh",
                "-c",
                "printf 'PNG'; sleep 30 & echo $! > \"$0\"",
                &f.path("sleeper2")
            ])
        ));
        let helpers = Helpers::new(f.path("sleeper2"));
        let started = Instant::now();
        let error = d.monitors().unwrap_err().to_string();
        let elapsed = started.elapsed();
        helpers.kill();
        assert!(elapsed < Duration::from_secs(2));
        assert!(
            error.contains("background process") && !error.contains("0 bytes"),
            "{error}"
        );
    }

    #[test]
    fn no_window_is_null_or_an_empty_object_in_any_spacing() {
        for nothing in [
            "",
            " \n",
            "null",
            " null\n",
            "{}",
            "{ }",
            "{\n}",
            "{\n  \n}\n",
        ] {
            assert!(is_nothing(nothing.as_bytes()), "{nothing:?}");
        }
        for something in ["{\"id\":\"w\"}", "[]", "0", "{", "x"] {
            assert!(!is_nothing(something.as_bytes()), "{something:?}");
        }
    }

    #[test]
    fn a_monitor_list_the_mapper_rejects_names_its_key() {
        let f = Fixture::new();
        let monitor = |id: &str, scale: &str| {
            format!(
                r#"{{"id":"{id}","bounds":{{"x":0,"y":0,"width":10,"height":10}},"scale_factor":{scale},"primary":true}}"#
            )
        };
        for (name, text, wanted) in [
            (
                "dup",
                format!("[{},{}]", monitor("A", "1.0"), monitor("A", "1.0")),
                "monitor",
            ),
            ("zero", format!("[{}]", monitor("A", "0")), "scale_factor"),
            (
                "negative",
                format!("[{}]", monitor("A", "-2.0")),
                "scale_factor",
            ),
        ] {
            f.text(&format!("{name}.json"), &text);
            let d = f.desktop(&format!(
                "capture = [\"true\"]\nmonitors = {}",
                argv(&["cat", &f.path(&format!("{name}.json"))])
            ));
            let error = d.monitors().unwrap_err().to_string();
            assert!(
                error.contains("observe.monitors:") && error.contains(wanted),
                "{name}: {error}"
            );
        }
    }

    #[test]
    fn a_chatty_command_is_not_cut_off_by_a_closed_error_pipe() {
        let f = Fixture::new();
        f.png("screen.png", 20, 10);
        // Far more than the 64 KiB of stderr that is kept. A closed pipe would
        // kill the shell with SIGPIPE on the first write past it.
        let script = format!(
            "i=0; while [ $i -lt 200 ]; do echo \"{}\" >&2; i=$((i+1)); done; cat {}",
            "x".repeat(1024),
            f.path("screen.png")
        );
        let d = f.desktop(&format!("capture = {}", argv(&["sh", "-c", &script])));
        assert_eq!(d.monitors().unwrap()[0].bounds.width, 20);
    }

    // ---- Observations that overlap, are interrupted, or are cancelled ----

    impl Fixture {
        /// A named pipe: a script that reads it stays blocked until the test
        /// releases it, and a script that writes it tells the test it got there.
        fn fifo(&self, name: &str) -> String {
            let path = self.path(name);
            assert!(
                Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            path
        }
    }

    /// Lets every reader of the pipe go. Opening it for reading and writing
    /// never blocks, even when its reader was killed.
    fn release(fifo: &str) {
        drop(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(fifo)
                .unwrap(),
        );
    }

    /// Blocks until a script writes to the pipe, so that the test only goes on
    /// once the command really is where it should be.
    fn wait_for(fifo: &str) {
        let (done, wait) = std::sync::mpsc::channel();
        let fifo = fifo.to_string();
        thread::spawn(move || done.send(std::fs::read(fifo).is_ok()));
        assert_eq!(
            wait.recv_timeout(Duration::from_secs(20)),
            Ok(true),
            "the command never got there"
        );
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Stops the runtime once its blocking workers have ended, and says how
    /// long that took. A worker still stuck in a command shows as a long wait.
    fn join_workers(rt: tokio::runtime::Runtime) -> Duration {
        let started = Instant::now();
        rt.shutdown_timeout(Duration::from_secs(8));
        started.elapsed()
    }

    const PROMPT: Duration = Duration::from_secs(6);

    /// Observes until `started` is written by one of its commands, then drops
    /// the observation, as `session_stop` does with the owner's job.
    fn start_then_interrupt(rt: &tokio::runtime::Runtime, d: &CustomDesktop, started: &str) {
        rt.block_on(async {
            let mut observation = Box::pin(d.observe(request(None)));
            let started = started.to_string();
            let reached = tokio::task::spawn_blocking(move || wait_for(&started));
            tokio::select! {
                result = &mut observation => panic!("it finished early: {result:?}"),
                reached = reached => reached.unwrap(),
            }
            drop(observation);
        });
    }

    /// A column-coded picture of a 300x100 desktop: red is half the column.
    fn coded_png(f: &Fixture) {
        RgbaImage::from_fn(300, 100, |x, _| Rgba([(x / 2) as u8, 0, 0, 255]))
            .save(f.path("whole.png"))
            .unwrap();
    }

    const LAYOUT_LEFT: &str = r#"[{"id":"A","bounds":{"x":-100,"y":0,"width":100,"height":100},"scale_factor":1.0,"primary":false},
        {"id":"B","bounds":{"x":0,"y":0,"width":200,"height":100},"scale_factor":1.0,"primary":true}]"#;

    #[test]
    fn clones_never_share_what_an_observation_has_measured() {
        let f = Fixture::new();
        coded_png(&f);
        f.text("left.json", LAYOUT_LEFT);
        f.text("right.json", LAYOUT_A);
        // The first query sees the desktop with B at x=0, every later one with
        // B at x=100.
        let script = r#"n=$(cat "$0" 2>/dev/null | wc -l); echo x >> "$0"; if [ "$n" -eq 0 ]; then cat "$1"; else cat "$2"; fi"#;
        let d = f.desktop(&format!(
            "capture = {}\nmonitors = {}",
            argv(&["cat", &f.path("whole.png")]),
            argv(&[
                "sh",
                "-c",
                script,
                &f.path("monitor-runs"),
                &f.path("left.json"),
                &f.path("right.json")
            ])
        ));
        // Two observations in flight, as an interrupted one and its successor
        // are: `a` measured first, `b` after it.
        let (a, b) = (d.clone(), d.clone());
        let a_monitors = a.monitors().unwrap();
        let b_monitors = b.monitors().unwrap();
        let a_bounds = a_monitors.iter().find(|m| m.id == "B").unwrap().bounds;
        let b_bounds = b_monitors.iter().find(|m| m.id == "B").unwrap().bounds;
        assert_eq!((a_bounds.x, b_bounds.x), (0, 100));
        // `a` goes on with its own desktop. Cropped by `b`'s, B would start at
        // column 0 instead of column 100 and still look like a success.
        let a_frame = a.capture(a_bounds).unwrap();
        assert_eq!(a_frame.dimensions(), (200, 100));
        assert_eq!(
            a_frame.get_pixel(0, 0).0,
            [50, 0, 0, 255],
            "pixels of A's B"
        );
        let b_frame = b.capture(b_bounds).unwrap();
        assert_eq!(
            b_frame.get_pixel(0, 0).0,
            [50, 0, 0, 255],
            "pixels of B's B"
        );
        // Each asked for the monitors once, and the captures reused them.
        assert_eq!(lines(&f.path("monitor-runs")), 2);
    }

    #[test]
    fn a_resumed_observation_is_not_disturbed_by_the_one_that_ran_meanwhile() {
        let f = Fixture::new();
        f.png("screen.png", 64, 32);
        let (started, hold) = (f.fifo("started"), f.fifo("hold"));
        let d = Arc::new(f.desktop(&format!(
            "capture = {}\nactive_window = {}",
            argv(&[
                "sh",
                "-c",
                r#"echo x >> "$0"; cat "$1""#,
                &f.path("captures"),
                &f.path("screen.png")
            ]),
            // Only the first observation is held in its window command.
            argv(&[
                "sh",
                "-c",
                r#"n=$(cat "$0" 2>/dev/null | wc -l); echo x >> "$0"; if [ "$n" -eq 0 ]; then echo > "$1"; read _ < "$2"; fi; echo null"#,
                &f.path("windows"),
                &started,
                &hold
            ])
        )));
        let rt = runtime();
        rt.block_on(async {
            let first = tokio::spawn({
                let d = d.clone();
                async move { d.observe(request(None)).await }
            });
            tokio::task::spawn_blocking(move || wait_for(&started))
                .await
                .unwrap();
            // The first is waiting in its window command. A second one runs
            // through while it waits.
            let second = tokio::time::timeout(PROMPT, d.observe(request(None)))
                .await
                .expect("the second observation is not blocked by the first")
                .expect("the second observation succeeds");
            assert_eq!(second.frame.dimensions(), (64, 32));
            release(&hold);
            let first = first
                .await
                .unwrap()
                .expect("the first resumes and succeeds");
            assert_eq!(first.frame.dimensions(), (64, 32));
        });
        join_workers(rt);
        // One screenshot per observation. The resumed one asked for none extra.
        assert_eq!(lines(&f.path("captures")), 2);
    }

    #[test]
    fn an_interrupted_observation_leaves_the_next_one_a_clean_slate() {
        let f = Fixture::new();
        f.png("screen.png", 64, 32);
        let (started, hold) = (f.fifo("started"), f.fifo("hold"));
        let d = f.desktop(&format!(
            "capture = {}\nactive_window = {}",
            argv(&[
                "sh",
                "-c",
                r#"echo x >> "$0"; cat "$1""#,
                &f.path("captures"),
                &f.path("screen.png")
            ]),
            argv(&[
                "sh",
                "-c",
                r#"n=$(cat "$0" 2>/dev/null | wc -l); echo x >> "$0"; if [ "$n" -eq 0 ]; then echo > "$1"; read _ < "$2"; fi; echo null"#,
                &f.path("windows"),
                &started,
                &hold
            ])
        ));
        let rt = runtime();
        // Interrupted while asking for the window. Then observed again.
        start_then_interrupt(&rt, &d, &started);
        let second = rt
            .block_on(d.observe(request(None)))
            .expect("the observation after an interrupted one succeeds");
        assert_eq!(second.frame.dimensions(), (64, 32));
        // Letting go of what the interrupted one waited for changes nothing.
        release(&hold);
        join_workers(rt);
        assert_eq!(lines(&f.path("captures")), 2, "no extra screenshot");
        assert_eq!(lines(&f.path("windows")), 2);
    }

    #[test]
    fn a_cancelled_observation_starts_no_further_command_and_its_worker_ends() {
        let f = Fixture::new();
        coded_png(&f);
        f.text("layout.json", LAYOUT_A);
        let (started, hold) = (f.fifo("started"), f.fifo("hold"));
        // Far longer than the wait below. The desktop default is 5s, and a
        // worker that ignores cancellation would otherwise die on that
        // timeout and still look like it had stopped in time.
        let d = CustomDesktop::new(
            config(&format!(
                "timeout_ms = 60000\n[observe]\ncapture = {}\nmonitors = {}\nactive_window = {}",
                argv(&[
                    "sh",
                    "-c",
                    r#"echo x >> "$0"; cat "$1""#,
                    &f.path("captures"),
                    &f.path("whole.png")
                ]),
                argv(&[
                    "sh",
                    "-c",
                    r#"echo $$ > "$0"; echo x >> "$1"; echo > "$2"; read _ < "$3"; cat "$4""#,
                    &f.path("helper.pid"),
                    &f.path("monitor-runs"),
                    &started,
                    &hold,
                    &f.path("layout.json")
                ]),
                argv(&[
                    "sh",
                    "-c",
                    r#"echo x >> "$0"; echo null"#,
                    &f.path("windows")
                ])
            ))
            .unwrap(),
        )
        .unwrap();
        let helpers = Helpers::new(f.path("helper.pid"));
        let rt = runtime();
        // observe.monitors is held, and the session is stopped meanwhile.
        // The fifo stays closed until the worker has ended, so the only way
        // out of `read` is the cancellation killing that command.
        start_then_interrupt(&rt, &d, &started);
        let waited = join_workers(rt);
        let alive = helpers
            .pids()
            .iter()
            .map(|&pid| exists(pid))
            .collect::<Vec<_>>();
        release(&hold);
        helpers.kill();
        assert!(
            waited < Duration::from_secs(2),
            "the worker did not end on cancellation: {waited:?}"
        );
        assert_eq!(alive, [false], "the monitors command was not reaped");
        assert_eq!(lines(&f.path("monitor-runs")), 1);
        assert_eq!(lines(&f.path("captures")), 0, "observe.capture was started");
        assert_eq!(
            lines(&f.path("windows")),
            0,
            "observe.active_window was started"
        );
    }

    #[test]
    fn nothing_is_started_for_an_observation_that_was_cancelled_between_commands() {
        let f = Fixture::new();
        f.text("layout.json", LAYOUT_A);
        // The capture and window programs do not exist, so a command that was
        // started anyway shows as `not installed` and not as a cancellation,
        // however quickly it would have been stopped.
        let d = f.desktop(&format!(
            "capture = [\"deskdive-no-such-capture\"]\nmonitors = {}\nactive_window = [\"deskdive-no-such-window\"]",
            argv(&["cat", &f.path("layout.json")])
        ));
        let cancel = CancellationToken::new();
        let driver = d.for_observation(cancel.clone());
        let monitors = driver.monitors().unwrap();
        // The session stops between two commands of the same observation.
        cancel.cancel();
        let bounds = monitors[1].bounds;
        assert!(matches!(
            driver.capture(bounds),
            Err(DesktopError::Cancelled)
        ));
        assert!(matches!(
            driver.active_window(),
            Err(DesktopError::Cancelled)
        ));
        assert!(matches!(driver.monitors(), Err(DesktopError::Cancelled)));
        // The desktop itself, and any observation after it, is unaffected.
        assert!(d.monitors().is_ok());
        assert!(matches!(
            d.capture(bounds),
            Err(DesktopError::Unavailable(_))
        ));
    }

    #[test]
    fn cancelling_kills_and_reaps_the_command_that_is_running() {
        let f = Fixture::new();
        let started = f.fifo("started");
        // A timeout that would not be reached, so only the cancel can stop it.
        let d = CustomDesktop::new(
            config(&format!(
                "timeout_ms = 60000\n[observe]\ncapture = {}",
                argv(&[
                    "sh",
                    "-c",
                    r#"echo $$ > "$0"; echo > "$1"; exec sleep 61"#,
                    &f.path("helper-pid"),
                    &started
                ])
            ))
            .unwrap(),
        )
        .unwrap();
        let rt = runtime();
        start_then_interrupt(&rt, &d, &started);
        let waited = join_workers(rt);
        let pid = std::fs::read_to_string(f.path("helper-pid")).unwrap();
        let pid = pid.trim();
        // A process that was killed but not waited for stays as a zombie, which
        // still has its entry.
        let lingers = Path::new("/proc").join(pid).exists();
        // Whatever the outcome, do not leave it behind.
        let _ = Command::new("kill")
            .args(["-9", pid])
            .stderr(Stdio::null())
            .status();
        assert!(waited < PROMPT, "the worker kept waiting: {waited:?}");
        assert!(!lingers, "the helper {pid} was not killed and reaped");
    }

    #[test]
    fn cancelling_during_pipe_grace_does_not_wait_on_a_grandchild() {
        let f = Fixture::new();
        let exited = f.fifo("exited");
        // The shell exits 0 and leaves a grandchild holding stdout. That is
        // the grace period. Cancelling then must not sit it out, and must not
        // come back as the inherited-stdout error.
        let script = r#"echo $$ > "$0"
            sleep 30 &
            echo $! > "$1"
            echo > "$2"
            exit 0"#;
        let d = CustomDesktop::new(
            config(&format!(
                "timeout_ms = 60000\n[observe]\ncapture = {}",
                argv(&[
                    "sh",
                    "-c",
                    script,
                    &f.path("shell-pid"),
                    &f.path("sleeper-pid"),
                    &exited,
                ])
            ))
            .unwrap(),
        )
        .unwrap();
        let shells = Helpers::new(f.path("shell-pid"));
        let sleepers = Helpers::new(f.path("sleeper-pid"));
        let cancel = CancellationToken::new();
        let driver = d.for_observation(cancel.clone());
        let (done, result) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let _ = done.send(driver.monitors());
        });
        wait_for(&exited);
        // `exists` stays true for a zombie, so this is the worker's `try_wait`
        // having reaped the shell: the grace period, not the still-running path.
        let shell = std::fs::read_to_string(f.path("shell-pid"))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        let give_up = Instant::now() + Duration::from_secs(2);
        while exists(shell) {
            assert!(
                Instant::now() < give_up,
                "the worker never reaped the shell, so it never reached the grace period"
            );
            thread::yield_now();
        }
        let sleeper = std::fs::read_to_string(f.path("sleeper-pid"))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        assert!(
            exists(sleeper),
            "the grandchild must still be holding stdout"
        );
        cancel.cancel();
        let started = Instant::now();
        let result = result.recv_timeout(Duration::from_secs(2));
        let elapsed = started.elapsed();
        // Before the assertions, so a failure does not leave the sleeper.
        sleepers.kill();
        shells.kill();
        let result = result.expect("the worker stayed blocked after cancellation");
        let _ = worker.join();
        assert!(
            matches!(result, Err(DesktopError::Cancelled)),
            "cancellation during grace became {result:?}"
        );
        assert!(
            elapsed < PIPE_GRACE / 2,
            "cancellation waited inside the grace period: {elapsed:?}"
        );
    }

    /// Threads and open descriptors of this process.
    fn footprint() -> (usize, usize) {
        let count = |dir| std::fs::read_dir(dir).unwrap().count();
        (count("/proc/self/task"), count("/proc/self/fd"))
    }

    #[test]
    fn normal_observations_leave_no_threads_or_descriptors_behind() {
        const PROBE: &str = "DESKDIVE_PIPE_LEAK_PROBE";
        const NAME: &str = "normal_observations_leave_no_threads_or_descriptors_behind";
        if std::env::var_os(PROBE).is_none() {
            // The test harness runs other tests on other threads, so the
            // counts are only meaningful in a process that runs this alone.
            let output = Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--test-threads=1", "--nocapture"])
                .env(PROBE, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("probe ran"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let f = Fixture::new();
        f.png("screen.png", 4, 3);
        // A successful command whose background helper inherits stderr and
        // outlives it, as a compositor helper or `notify-send` might.
        let script = r#"sleep 30 >/dev/null & echo $! >> "$0"; cat "$1""#;
        let d = f.desktop(&format!(
            "capture = {}",
            argv(&[
                "sh",
                "-c",
                script,
                &f.path("helpers"),
                &f.path("screen.png")
            ])
        ));
        let helpers = Helpers::new(f.path("helpers"));
        let observe = || assert_eq!(d.monitors().unwrap()[0].bounds.width, 4);
        observe();
        let (threads, fds) = footprint();
        let started = Instant::now();
        for _ in 0..8 {
            observe();
        }
        let elapsed = started.elapsed();
        let after = footprint();
        helpers.kill();
        // A stderr that a helper holds open is not waited for after success.
        assert!(elapsed < PIPE_GRACE * 4, "8 observations took {elapsed:?}");
        println!("probe ran: before {threads} threads / {fds} fds, after {after:?}");
        assert_eq!(
            after,
            (threads, fds),
            "8 more observations changed (threads, fds) from {:?} to {after:?}",
            (threads, fds)
        );
    }
}
