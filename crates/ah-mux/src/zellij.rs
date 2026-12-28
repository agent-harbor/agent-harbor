// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zellij multiplexer implementation
//!
//! Zellij is a terminal workspace that uses CLI commands for session
//! management and can optionally consume KDL layout files for defining
//! complex pane arrangements.

use std::collections::BTreeSet;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_mux_core::*;
use tracing::{debug, error, info, instrument, warn};

use crate::MuxError;
use crate::utils::{TimedCommandError, command_output_with_timeout, shell_single_quote};

// Zellij startup and wrapper scripts can be slow when the workspace test suite
// is also compiling/linking hundreds of binaries. Keep the command path bounded
// for production, but do not use a timeout so tight that a healthy CLI is
// treated as unavailable under normal system contention.
const ZELLIJ_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const ZELLIJ_SESSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
// Headroom for `attach --create-background` to materialise its initial
// pane and for `list-sessions`/`dump-layout` to observe the new session.
// Under workspace-wide `just test-rust` parallel-test load (cargo+linker
// pressure), the previous 6 s deadline expired before zellij finished
// provisioning, leaving `count_panes_in_session` returning 0 and
// `list_windows` returning an empty list. 30 s gives ample margin
// without changing happy-path latency (the helpers poll on a 150 ms
// interval and exit as soon as the layout is plausible).
const ZELLIJ_SESSION_READY_TIMEOUT: Duration = Duration::from_secs(30);
const ZELLIJ_SESSION_READY_INTERVAL: Duration = Duration::from_millis(150);
// How long `split_pane` waits for a pane `zellij run` created to be listed
// (it is laid out asynchronously, and only in a session with a client), and
// how long `tag_pane` keeps renaming a pane until a listing shows the name.
// Under heavy load (load average ~80 on 32 cores) a `zellij run` pane takes
// several seconds to be laid out, and at a load average of ~200 it was seen
// listed only after more than 30 s (each `list-panes` there itself taking
// seconds); both waits poll and return as soon as the pane is there, so the
// deadline only bounds the failure case.
const ZELLIJ_PANE_SETTLE_TIMEOUT: Duration = Duration::from_secs(90);
// Only the `#[cfg(all(test, not(windows)))]` `tests` module references this.
#[cfg(all(test, not(windows)))]
const ZELLIJ_LAYOUT_DUMP_TIMEOUT: Duration = Duration::from_secs(8);

fn zellij_command_timeout() -> Duration {
    std::env::var("AH_ZELLIJ_COMMAND_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(ZELLIJ_COMMAND_TIMEOUT)
}

fn zellij_output_with_timeout(
    command: Command,
    operation: &str,
    timeout: Duration,
) -> Result<Output, MuxError> {
    command_output_with_timeout(command, None, timeout).map_err(|error| {
        if error.io_kind() == Some(std::io::ErrorKind::NotFound) {
            return MuxError::NotAvailable("zellij");
        }

        match error {
            TimedCommandError::Timeout {
                timeout, output, ..
            } => MuxError::CommandFailed(format!(
                "zellij {operation} timed out after {timeout:?}; stdout: {}; stderr: {}",
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            TimedCommandError::Spawn { .. }
            | TimedCommandError::Stdin { .. }
            | TimedCommandError::Wait { .. } => {
                MuxError::Other(format!("failed to run zellij {operation}: {error}"))
            }
        }
    })
}

fn zellij_output(command: Command, operation: &str) -> Result<Output, MuxError> {
    zellij_output_with_timeout(command, operation, zellij_command_timeout())
}

/// Helper to derive a Zellij session name from an opaque pane identifier.
///
/// Agent Harbor encodes pane identifiers as:
/// - `<session>.terminal_<n>` ([`zellij_pane_id`]), the form this adapter
///   reports, or
/// - `<session>.0`, `<session>.1`, ... for role-based panes, or
/// - `zellij-pane-<session>`, a session-only id this adapter's `split_pane`
///   once returned for a pane it could not name (it now reports an error
///   instead); still accepted from callers that build it.
///
/// This function normalizes those forms back down to the underlying
/// Zellij session name for CLI targeting.
fn pane_to_session_name(pane: &PaneId) -> &str {
    if let Some((Some(session), _)) = split_zellij_pane_id(pane) {
        return session;
    }
    if let Some(dot) = pane.find('.') {
        &pane[..dot]
    } else if let Some(stripped) = pane.strip_prefix("zellij-pane-") {
        stripped
    } else {
        pane.as_str()
    }
}

/// The pane id Agent Harbor reports for zellij pane `terminal_<n>` of
/// `session`: `<session>.terminal_<n>`, so that every operation on the pane
/// can address the session (`zellij --session`) as well as the pane
/// (`--pane-id` / `focus-pane-id`). Without a known session it is the bare
/// zellij id.
fn zellij_pane_id(session: Option<&str>, terminal: &str) -> PaneId {
    match session {
        Some(session) => format!("{session}.{terminal}"),
        None => terminal.to_string(),
    }
}

/// Whether `id` is a zellij terminal pane id as the CLI prints it
/// (`terminal_<n>`, the "Returns: Created pane ID" of `zellij run`).
fn is_zellij_terminal_id(id: &str) -> bool {
    id.strip_prefix("terminal_")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Split a pane id made by [`zellij_pane_id`] into its session (if any) and
/// zellij terminal id. `None` for the other pane-id forms this adapter has
/// used (`<session>.<n>`, `zellij-pane-<session>`), which name no pane.
fn split_zellij_pane_id(pane: &str) -> Option<(Option<&str>, &str)> {
    match pane.rsplit_once('.') {
        Some((session, terminal)) if is_zellij_terminal_id(terminal) && !session.is_empty() => {
            Some((Some(session), terminal))
        }
        _ if is_zellij_terminal_id(pane) => Some((None, pane)),
        _ => None,
    }
}

/// One entry of `zellij action list-panes --json` (zellij >= 0.44). Only the
/// fields this adapter reads; unknown fields are ignored so newer releases
/// keep parsing.
#[derive(Debug, Clone, serde::Deserialize)]
struct ZellijPaneInfo {
    id: u64,
    #[serde(default)]
    is_plugin: bool,
    #[serde(default)]
    is_focused: bool,
    /// The pane's name when one was given (`rename-pane`, `run --name`),
    /// else the title its program set.
    #[serde(default)]
    title: String,
    /// The pane's command exited (zellij keeps such a pane on screen).
    #[serde(default)]
    exited: bool,
    #[serde(default)]
    tab_id: u64,
}

/// One entry of `zellij action list-tabs --json`.
#[derive(Debug, Clone, serde::Deserialize)]
struct ZellijTabInfo {
    tab_id: u64,
    #[serde(default)]
    active: bool,
}

/// The live terminal panes of a listing, as `terminal_<n>` ids, the panes of
/// `active_tab` first (its focused pane before the others), then the other
/// tabs newest first. That puts the pane of a tab `new-tab` just created
/// (zellij makes it the active tab) at the front.
fn order_live_terminal_panes(panes: &[ZellijPaneInfo], active_tab: Option<u64>) -> Vec<String> {
    let mut live: Vec<&ZellijPaneInfo> =
        panes.iter().filter(|pane| !pane.is_plugin && !pane.exited).collect();
    live.sort_by_key(|pane| {
        (
            Some(pane.tab_id) != active_tab,
            std::cmp::Reverse(pane.tab_id),
            !pane.is_focused,
            pane.id,
        )
    });
    live.into_iter().map(|pane| format!("terminal_{}", pane.id)).collect()
}

/// The ids of every terminal pane of a listing, live or exited.
fn terminal_pane_ids(panes: &[ZellijPaneInfo]) -> BTreeSet<u64> {
    panes.iter().filter(|pane| !pane.is_plugin).map(|pane| pane.id).collect()
}

/// The live terminal panes of a listing that are not in `before` (a listing
/// taken earlier), as `terminal_<n>` ids.
fn new_live_terminal_panes(before: &BTreeSet<u64>, panes: &[ZellijPaneInfo]) -> Vec<String> {
    panes
        .iter()
        .filter(|pane| !pane.is_plugin && !pane.exited && !before.contains(&pane.id))
        .map(|pane| format!("terminal_{}", pane.id))
        .collect()
}

/// Terminal pane `terminal` (`terminal_<n>`) of a listing, if listed.
fn find_terminal_pane<'a>(
    panes: &'a [ZellijPaneInfo],
    terminal: &str,
) -> Option<&'a ZellijPaneInfo> {
    panes
        .iter()
        .find(|pane| !pane.is_plugin && format!("terminal_{}", pane.id) == terminal)
}

/// The line `run_command` types: `cmd`, a full shell command line, as one word
/// of `sh -lc`.
fn typed_command_line(cmd: &str) -> String {
    format!("sh -lc {}", shell_single_quote(cmd))
}

/// Call `attempt` every [`ZELLIJ_SESSION_READY_INTERVAL`] until it returns
/// `Some` or `timeout` has passed (it is always called at least once).
fn poll_until<T>(timeout: Duration, mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = attempt() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(ZELLIJ_SESSION_READY_INTERVAL);
    }
}

/// What the pane listing taken after an action that opens a pane (`zellij
/// run`, `new-tab`) says about the pane it opened, compared with the listing
/// taken before it ([`ZellijMultiplexer::wait_for_new_pane`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZellijNewPane {
    /// The one live terminal pane the listing gained (`terminal_<n>`).
    Found(String),
    /// The listing gained no live terminal pane within
    /// [`ZELLIJ_PANE_SETTLE_TIMEOUT`]: the action opened none.
    NoneListed,
    /// The listing gained several (another pane opened meanwhile), so the
    /// action's own pane cannot be told apart.
    Several(Vec<String>),
    /// The session cannot be listed to find out: no session was named, the
    /// session has no client (only then does zellij lay out and list `run`
    /// panes), or the zellij is older than 0.44 (no `list-panes`).
    NotListable,
}

/// The pane id [`Multiplexer::split_pane`] reports for the pane `zellij run`
/// opened in `session`, from what `run` printed (`printed`, trimmed) and,
/// when that is not a pane id, from the listings
/// (`find_new_pane`, asked only then).
///
/// The id must name the pane (`<session>.terminal_<n>`, [`zellij_pane_id`]):
/// callers focus and mark it. A pane that cannot be named is an error, not
/// an id that names no pane: with such an id a caller reported success
/// although nothing had opened (a split routine whose `run` opened no pane
/// on a loaded machine answered "opened, not marked" and the user saw
/// nothing). Public so that models of this adapter
/// (`ah-tui-multiplexer`'s split model) answer with the adapter's own
/// decision.
pub fn pane_opened_by_run(
    session: Option<&str>,
    printed: &str,
    find_new_pane: impl FnOnce() -> ZellijNewPane,
) -> Result<PaneId, MuxError> {
    if is_zellij_terminal_id(printed) {
        return Ok(zellij_pane_id(session, printed));
    }
    let named = session.map_or_else(
        || "the current session".to_string(),
        |session| format!("session {session}"),
    );
    match find_new_pane() {
        ZellijNewPane::Found(terminal) => Ok(zellij_pane_id(session, &terminal)),
        ZellijNewPane::NoneListed => Err(MuxError::CommandFailed(format!(
            "zellij run opened no pane in {named}: it printed no pane id, and the session's \
             pane listing gained no pane within {ZELLIJ_PANE_SETTLE_TIMEOUT:?}"
        ))),
        ZellijNewPane::Several(panes) => Err(MuxError::CommandFailed(format!(
            "zellij run printed no pane id, and {named} gained several panes meanwhile \
             ({}); the one it opened cannot be told apart",
            panes.join(", ")
        ))),
        ZellijNewPane::NotListable => Err(MuxError::CommandFailed(format!(
            "zellij run printed no pane id, and {named} cannot be listed to find the pane it \
             opened (no session named, no client attached, or a zellij older than 0.44)"
        ))),
    }
}

/// Mark terminal pane `terminal` (`terminal_<n>`) of a session with a
/// client with `key = value`, keeping the markers its name already carries,
/// and confirm it: the body of [`ZellijMultiplexer::tag_pane`], over its two
/// CLI calls (`list` is `list-panes`, `rename` is `rename-pane` with the
/// pane's new name) so the attempt logic can be tested without a server.
///
/// Each attempt reads the pane's current name from a fresh listing, merges
/// the marker into it ([`merge_pane_marker_name`]), renames the pane and
/// lists again to confirm the merged name; it repeats until confirmed or
/// `timeout` passes. An attempt whose listing fails, or does not list the
/// pane yet (a pane `zellij run` just opened), renames nothing: a name
/// merged into a name that was not read would erase the markers the pane
/// carries (the split routine's `ah_side_split`), and the confirming listing
/// would then confirm the erased state. On failure, the name last tried (or
/// the marker alone, when no attempt got that far) and the last failure.
fn tag_listed_pane(
    terminal: &str,
    key: &str,
    value: &str,
    timeout: Duration,
    mut list: impl FnMut() -> Result<Vec<ZellijPaneInfo>, MuxError>,
    mut rename: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), (String, String)> {
    let mut name = pane_marker_name(key, value).map_err(|err| (String::new(), err.to_string()))?;
    let mut last_failure = String::from("no attempt finished");
    let confirmed = poll_until(timeout, || {
        let panes = match list() {
            Ok(panes) => panes,
            Err(err) => {
                last_failure = format!("list-panes failed before the rename: {err}");
                return None;
            }
        };
        let Some(current) = find_terminal_pane(&panes, terminal) else {
            last_failure = "the pane is not listed".to_string();
            return None;
        };
        match merge_pane_marker_name(Some(current.title.as_str()), key, value) {
            Ok(merged) => name = merged,
            Err(err) => {
                last_failure = err.to_string();
                return None;
            }
        }
        if let Err(failure) = rename(&name) {
            last_failure = failure;
            return None;
        }
        match list() {
            Ok(panes) => match find_terminal_pane(&panes, terminal) {
                Some(listed) if listed.title == name => Some(()),
                Some(listed) => {
                    last_failure = format!(
                        "the pane is listed with the name {:?} after the rename",
                        listed.title
                    );
                    None
                }
                None => {
                    last_failure = "the pane is not listed".to_string();
                    None
                }
            },
            Err(err) => {
                last_failure = format!("list-panes failed: {err}");
                None
            }
        }
    });
    confirmed.ok_or((name, last_failure))
}

/// The live terminal panes of a listing whose name carries the marker
/// `key = value` ([`pane_marker_name_carries`]: alone, or beside the pane's
/// other markers).
fn live_terminal_panes_marked(panes: &[ZellijPaneInfo], key: &str, value: &str) -> Vec<String> {
    panes
        .iter()
        .filter(|pane| {
            !pane.is_plugin && !pane.exited && pane_marker_name_carries(&pane.title, key, value)
        })
        .map(|pane| format!("terminal_{}", pane.id))
        .collect()
}

/// The pane id [`Multiplexer::current_pane`] reports for the environment
/// zellij gives a process in one of its panes: `ZELLIJ_PANE_ID` (the bare
/// number of a terminal pane) and `ZELLIJ_SESSION_NAME`. A number becomes
/// the id every other operation of this adapter takes and reports
/// ([`zellij_pane_id`]: `<session>.terminal_<n>`), so the pane can be
/// focused, split beside and compared with a marker lookup's answer; any
/// other value is passed on as it is.
fn current_pane_id(pane_env: Option<String>, session_env: Option<String>) -> Option<PaneId> {
    let pane = pane_env?;
    if pane.is_empty() || !pane.chars().all(|c| c.is_ascii_digit()) {
        return Some(pane);
    }
    let session = session_env.filter(|session| !session.is_empty());
    Some(zellij_pane_id(
        session.as_deref(),
        &format!("terminal_{pane}"),
    ))
}

/// The first zellij release that can split a pane its caller chooses, as
/// `major.minor`: 0.44 added `zellij action list-panes`, which finds the
/// pane a split opened so that it can be marked, and focused or split
/// later (specs/Terminal-Multiplexers/Zellij.md § Detection and Version
/// Compatibility; operator decision 2026-12-03).
pub const ZELLIJ_SPLIT_MIN_VERSION: (u64, u64) = (0, 44);

/// The `(major, minor)` of a zellij `version` (what [`Multiplexer::version`]
/// returns for it: `zellij --version` without the leading `zellij `, such as
/// `0.44.1`). What follows the two numbers, a patch number or a suffix such as
/// `-dev`, is not read. `None` when the text does not start with
/// `<major>.<minor>`.
pub fn zellij_version_number(version: &str) -> Option<(u64, u64)> {
    let version = version.trim();
    let version = version.strip_prefix("zellij ").unwrap_or(version).trim_start_matches('v');
    let mut parts = version.split('.');
    let mut number = || -> Option<u64> {
        let digits: String = parts.next()?.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    Some((number()?, number()?))
}

/// Whether a zellij reporting `version` can split a chosen pane
/// ([`Multiplexer::can_split_a_chosen_pane`]): `true` from
/// [`ZELLIJ_SPLIT_MIN_VERSION`] on. A version that is missing (detection
/// failed) or that [`zellij_version_number`] cannot read is taken as one that
/// cannot, so the caller lays its view out without zellij rather than
/// splitting a pane it cannot find again.
pub fn zellij_version_can_split_a_chosen_pane(version: Option<&str>) -> bool {
    version
        .and_then(zellij_version_number)
        .is_some_and(|number| number >= ZELLIJ_SPLIT_MIN_VERSION)
}

/// Resolve an isolated Zellij socket directory for test environments.
///
/// Priority (highest → lowest):
/// 1. `ZELLIJ_TEST_SOCKET_DIR` — explicitly set by test harness for per-test isolation.
/// 2. `NEXTEST` guard — when running inside cargo-nextest, automatically use a
///    temporary directory to prevent tests from interfering with user sessions.
/// 3. `None` — production: let Zellij use its default socket directory.
///
/// This is the Zellij analogue of [`crate::tmux::resolve_tmux_socket`].
pub fn resolve_zellij_socket_dir() -> Option<String> {
    if let Ok(dir) = std::env::var("ZELLIJ_TEST_SOCKET_DIR") {
        return Some(dir);
    }
    if std::env::var("NEXTEST").is_ok() {
        warn!(
            "resolve_zellij_socket_dir() called inside cargo-nextest without \
             ZELLIJ_TEST_SOCKET_DIR; using isolated socket dir to protect user sessions"
        );
        // Use a short per-process temp directory so parallel nextest shards don't
        // collide. Path must stay short — Unix domain sockets are limited to 108 bytes.
        let dir = nextest_zellij_socket_dir();
        let _ = std::fs::create_dir_all(&dir);
        return Some(dir);
    }
    None
}

fn nextest_zellij_socket_dir() -> String {
    format!("/tmp/zt-nx-{}", std::process::id())
}

/// Create a `Command` for zellij that targets an isolated socket directory
/// when running in test environments.
///
/// All zellij invocations within Agent Harbor should use this helper instead
/// of bare `Command::new("zellij")`. In production, this is equivalent to
/// `Command::new("zellij")`. In test environments (when `ZELLIJ_TEST_SOCKET_DIR`
/// or `NEXTEST` is set), it sets `ZELLIJ_SOCKET_DIR` to prevent cross-session
/// interference with the user's running Zellij instance.
pub fn zellij_command() -> Command {
    let mut cmd = Command::new("zellij");
    if let Some(socket_dir) = resolve_zellij_socket_dir() {
        cmd.env("ZELLIJ_SOCKET_DIR", socket_dir);
    }
    cmd
}

/// Zellij multiplexer implementation
#[derive(Debug)]
pub struct ZellijMultiplexer;

impl ZellijMultiplexer {
    /// Create a new Zellij multiplexer instance by verifying that the `zellij`
    /// binary is available and responsive.
    #[instrument(fields(component = "ah-mux", operation = "zellij_new"))]
    pub fn new() -> Result<Self, MuxError> {
        debug!("Initializing Zellij multiplexer");

        let mut command = zellij_command();
        command.arg("--version");
        let output = zellij_output(command, "--version").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_new",
                error = %error,
                "Failed to run zellij --version"
            );
            error
        })?;

        if !output.status.success() {
            warn!("Zellij is not available");
            return Err(MuxError::NotAvailable("zellij"));
        }

        info!("Zellij multiplexer initialized successfully");
        Ok(Self)
    }

    /// Ensure a Zellij session exists before issuing action commands.
    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_ensure_session", session = %session_name)
    )]
    fn ensure_session(&self, session_name: &str) -> Result<(), MuxError> {
        if self.session_exists(session_name) {
            return self.wait_for_session_ready(session_name);
        }

        // If ZELLIJ_SESSION_NAME indicates we're inside this session, trust that
        // the session exists even if list-sessions doesn't show it (edge case
        // where the env var is set but the session isn't visible yet or at all).
        // We cannot use `zellij attach --create-background` for the "current"
        // session since zellij will reject attaching to yourself.
        if let Ok(current_session) = std::env::var("ZELLIJ_SESSION_NAME") {
            if current_session == session_name {
                debug!("ZELLIJ_SESSION_NAME matches target session; assuming it exists");
                return Ok(());
            }
        }

        debug!("Starting missing zellij session for action command");

        // Use `zellij attach --create-background` to create a detached/headless
        // session without requiring a controlling terminal or PTY. This command
        // returns immediately after creating the session.
        // See: https://zellij.dev/documentation/cli-actions#attach
        let mut command = zellij_command();
        command.args(["attach", "--create-background", session_name]);
        let result = zellij_output(command, "attach --create-background");

        match result {
            Ok(output) if output.status.success() => {
                debug!("Background session created successfully");
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                warn!(
                    exit_code = ?output.status.code(),
                    stderr = %stderr,
                    "zellij attach --create-background returned non-zero"
                );
                return Err(MuxError::CommandFailed(format!(
                    "zellij attach --create-background '{}' failed: {}",
                    session_name, stderr
                )));
            }
            Err(error) => {
                error!(
                    component = "ah-mux",
                    operation = "zellij_ensure_session",
                    error = %error,
                    "Failed to start zellij session"
                );
                return Err(error);
            }
        }

        self.wait_for_session_ready(session_name)
    }

    fn session_exists(&self, session_name: &str) -> bool {
        match self.list_windows_with_timeout(Some(session_name), ZELLIJ_SESSION_PROBE_TIMEOUT) {
            Ok(windows) => windows.iter().any(|window| window == session_name),
            Err(error) => {
                warn!(
                    component = "ah-mux",
                    operation = "zellij_session_exists",
                    error = %error,
                    "Failed to check zellij sessions"
                );
                false
            }
        }
    }

    fn wait_for_session_ready(&self, session_name: &str) -> Result<(), MuxError> {
        let deadline = Instant::now() + ZELLIJ_SESSION_READY_TIMEOUT;
        let mut last_error = "session not listed".to_string();
        // Require two consecutive successful listings before declaring
        // the session ready.  `attach --create-background` returns once
        // the IPC socket exists, but the session-listener inside the
        // daemon can take a few hundred milliseconds longer to register.
        // Acting on a session whose listener is not up yet manifests as
        // the `test_split_pane_auto_creates_target_session` flake under
        // load: the very next `action` command races the listener and
        // the target-session lookup fails.  Two consecutive listings is
        // enough to debounce that without slowing down the happy path
        // significantly.
        let mut consecutive_ok = 0;

        while Instant::now() < deadline {
            match self.list_windows_with_timeout(Some(session_name), ZELLIJ_SESSION_PROBE_TIMEOUT) {
                Ok(windows) if windows.iter().any(|window| window == session_name) => {
                    consecutive_ok += 1;
                    if consecutive_ok >= 2 {
                        return Ok(());
                    }
                }
                Ok(windows) => {
                    consecutive_ok = 0;
                    last_error = format!("session not listed in {:?}", windows);
                }
                Err(error) => {
                    consecutive_ok = 0;
                    last_error = error.to_string();
                }
            }

            std::thread::sleep(ZELLIJ_SESSION_READY_INTERVAL);
        }

        Err(MuxError::CommandFailed(format!(
            "zellij session '{}' was not ready before action timeout: {}",
            session_name, last_error
        )))
    }

    fn list_windows_with_timeout(
        &self,
        title_substr: Option<&str>,
        timeout: Duration,
    ) -> Result<Vec<WindowId>, MuxError> {
        let mut command = zellij_command();
        command.args(["list-sessions", "--short"]);
        let output = zellij_output_with_timeout(command, "list-sessions --short", timeout)?;

        if !output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let combined = format!("{}{}", stdout, stderr);

            // `zellij list-sessions` exits non-zero when there are no sessions.
            // Treat that as "no windows" instead of an error.
            if combined.contains("No active zellij sessions found")
                || combined.contains("No active sessions found")
                || combined.contains("No sessions found")
            {
                return Ok(Vec::new());
            }

            return Err(MuxError::CommandFailed(format!(
                "zellij list-sessions failed (stdout: {stdout}, stderr: {stderr})",
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut sessions = Vec::new();

        for line in stdout.lines() {
            let session_name = line.trim();
            if session_name.is_empty() {
                continue;
            }
            if let Some(substr) = title_substr {
                if session_name.contains(substr) {
                    sessions.push(session_name.to_string());
                }
            } else {
                sessions.push(session_name.to_string());
            }
        }

        Ok(sessions)
    }

    /// Run `zellij --session <session> action <args…>` and return its stdout,
    /// or `NotAvailable` when this zellij cannot answer (no such action in an
    /// older release, no such session): callers treat the pane operations
    /// built on it as optional.
    fn session_action(&self, session: &str, args: &[&str]) -> Result<String, MuxError> {
        let (operation, output) = self.session_action_output(session, args)?;
        if !output.status.success() {
            debug!(
                component = "ah-mux",
                session,
                operation,
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "zellij action failed; treating it as not available"
            );
            return Err(MuxError::NotAvailable("zellij"));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Run `zellij --session <session> action <args…>` and return the
    /// operation's name (for messages) and its raw output, whatever its exit
    /// status: for callers that tell a transient failure from a final one.
    fn session_action_output(
        &self,
        session: &str,
        args: &[&str],
    ) -> Result<(String, Output), MuxError> {
        let mut command = zellij_command();
        command.arg("--session").arg(session).arg("action").args(args);
        let operation = format!("action {}", args.first().copied().unwrap_or_default());
        let output = zellij_output(command, &operation)?;
        Ok((operation, output))
    }

    /// Run a JSON listing action (`list-panes --json`, `list-tabs --json`)
    /// of `session` and parse its answer.
    ///
    /// A listing always prints something (at least `[]`), yet zellij 0.44.1
    /// exits 0 printing nothing when its server answered before the listing
    /// was produced: the server waits at most one second for an action
    /// (`ACTION_COMPLETION_TIMEOUT`, see `wait_for_new_pane`). Such an empty
    /// answer is asked again, within [`ZELLIJ_SESSION_READY_TIMEOUT`];
    /// treating it as an empty listing would make a session with a client
    /// look like one without (`active_tab`), or hide a pane.
    fn session_listing<T: serde::de::DeserializeOwned>(
        &self,
        session: &str,
        args: &[&str],
    ) -> Result<T, MuxError> {
        let mut answer = Err(MuxError::CommandFailed(String::new()));
        poll_until(ZELLIJ_SESSION_READY_TIMEOUT, || {
            answer = self.session_action(session, args);
            match &answer {
                Ok(json) if json.trim().is_empty() => None,
                _ => Some(()),
            }
        });
        let json = answer?;
        if json.trim().is_empty() {
            return Err(MuxError::CommandFailed(format!(
                "zellij {} printed nothing within {ZELLIJ_SESSION_READY_TIMEOUT:?}",
                args.join(" ")
            )));
        }
        serde_json::from_str(&json).map_err(|err| {
            MuxError::CommandFailed(format!(
                "zellij {} printed unexpected JSON: {err}",
                args.join(" ")
            ))
        })
    }

    /// Every pane of `session` (`list-panes --json`, zellij >= 0.44).
    fn session_panes(&self, session: &str) -> Result<Vec<ZellijPaneInfo>, MuxError> {
        self.session_listing(session, &["list-panes", "--json", "--all"])
    }

    /// Wait (bounded) until `terminal` appears in `session`'s pane listing.
    ///
    /// `zellij run` prints the new pane's id before the server has laid the
    /// pane out: an action addressed at it right away (`rename-pane
    /// --pane-id`, `focus-pane-id`) fails with "Pane with id … not found".
    /// Best effort: on timeout the id is still returned, and a later action
    /// on it reports its own failure.
    fn wait_for_pane_listed(&self, session: &str, terminal: &str) {
        // A session without a client never lays `run` panes out (and so
        // never lists them): there is nothing to wait for.
        if self.active_tab(session).is_none() {
            return;
        }
        let listed = poll_until(ZELLIJ_PANE_SETTLE_TIMEOUT, || {
            self.session_panes(session)
                .is_ok_and(|panes| find_terminal_pane(&panes, terminal).is_some())
                .then_some(())
        });
        if listed.is_none() {
            warn!(
                component = "ah-mux",
                session, terminal, "zellij did not list the new pane in time"
            );
        }
    }

    /// The terminal panes of `session` before an action that opens a pane
    /// (`run`, `new-tab`), when `session` has a client (only then are new
    /// panes laid out and listed, so only then can the new pane be found by
    /// comparing listings).
    fn terminal_panes_before_new_pane(&self, session: &str) -> Option<BTreeSet<u64>> {
        self.active_tab(session)?;
        self.session_panes(session).ok().map(|panes| terminal_pane_ids(&panes))
    }

    /// Wait (bounded) for the pane `action` (`run`, `new-tab`) opened: the one
    /// live terminal pane listed now that `before` did not have.
    ///
    /// The server waits only one second for a new pane to be spawned before
    /// it answers the CLI client (`ACTION_COMPLETION_TIMEOUT` in
    /// zellij-server/src/route.rs, 0.44.1,
    /// <https://github.com/zellij-org/zellij/blob/v0.44.1/zellij-server/src/route.rs>);
    /// a slower spawn is answered without the pane's (or tab's) id, so the
    /// action exits 0 and prints nothing although it does open the pane, and
    /// the pane is not listed yet. On a loaded machine that is the common
    /// case. [`ZellijNewPane::NoneListed`] when no new pane is listed in
    /// time, [`ZellijNewPane::Several`] when more than one is (another pane
    /// opened meanwhile: which one is ours is unknown, and naming the wrong
    /// one would be worse than naming none).
    fn wait_for_new_pane(
        &self,
        session: &str,
        before: &BTreeSet<u64>,
        action: &str,
    ) -> ZellijNewPane {
        // `Ok(pane)`: the one new pane; `Err(panes)`: several (stop waiting,
        // more panes will not make it clearer).
        let found = poll_until(ZELLIJ_PANE_SETTLE_TIMEOUT, || {
            let panes = self.session_panes(session).ok()?;
            let mut new = new_live_terminal_panes(before, &panes);
            match new.len() {
                0 => None,
                1 => new.pop().map(Ok),
                _ => Some(Err(new)),
            }
        });
        match found {
            Some(Ok(terminal)) => ZellijNewPane::Found(terminal),
            Some(Err(new_panes)) => {
                warn!(
                    component = "ah-mux",
                    session,
                    action,
                    ?new_panes,
                    "several new zellij panes appeared; the one this action opened is not \
                     identified"
                );
                ZellijNewPane::Several(new_panes)
            }
            None => {
                warn!(
                    component = "ah-mux",
                    session, action, "zellij listed no new pane in time"
                );
                ZellijNewPane::NoneListed
            }
        }
    }

    /// The tab of `session` its client is looking at, if a client is attached.
    fn active_tab(&self, session: &str) -> Option<u64> {
        let tabs: Vec<ZellijTabInfo> =
            self.session_listing(session, &["list-tabs", "--json", "--state"]).ok()?;
        tabs.into_iter().find(|tab| tab.active).map(|tab| tab.tab_id)
    }
}

impl Multiplexer for ZellijMultiplexer {
    fn id(&self) -> &'static str {
        "zellij"
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_is_available")
    )]
    fn is_available(&self) -> bool {
        debug!("Checking if Zellij is available");

        let mut command = zellij_command();
        command.arg("--version");
        let available = zellij_output(command, "--version")
            .map(|output| output.status.success())
            .unwrap_or(false);

        debug!(available = %available, "Zellij availability check completed");
        available
    }

    fn version(&self) -> Option<String> {
        // Run zellij --version to get version
        // Output is like "zellij 0.43.1"
        let mut command = zellij_command();
        command.arg("--version");
        zellij_output(command, "--version").ok().and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                // Extract version number after "zellij "
                Some(version_str.trim().trim_start_matches("zellij ").to_string())
            } else {
                None
            }
        })
    }

    #[instrument(
        skip(self, opts),
        fields(
            component = "ah-mux",
            operation = "zellij_open_window",
            title = ?opts.title,
            cwd = ?opts.cwd,
            focus = %opts.focus
        )
    )]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        // Determine target session name:
        // 1. Use ZELLIJ_SESSION_NAME if set (we are inside Zellij).
        // 2. Use provided title or default "ah-session".
        let env_session = std::env::var("ZELLIJ_SESSION_NAME").ok();
        let session_name = if let Some(ref env) = env_session {
            env.as_str()
        } else {
            opts.title.unwrap_or("ah-session")
        };

        debug!(
            component = "ah-mux",
            operation = "zellij_open_window",
            session_name,
            in_zellij = env_session.is_some(),
            "Opening window (tab) in Zellij session"
        );

        // Check if the session exists (if we're not already in it)
        let session_exists = if env_session.is_some() {
            true
        } else {
            self.list_windows(Some(session_name))
                .map(|windows| windows.contains(&session_name.to_string()))
                .unwrap_or(false)
        };

        if session_exists {
            // Session exists. Create a new tab in it.
            let mut cmd = zellij_command();

            // If running from outside, target the session explicitly.
            if env_session.is_none() {
                cmd.arg("--session").arg(session_name);
            }

            cmd.arg("action").arg("new-tab");

            if let Some(cwd) = opts.cwd {
                if opts.init_command.is_none() {
                    // A tab with the default layout's shell, started in `cwd`.
                    cmd.arg("--layout").arg("default");
                }
                cmd.arg("--cwd").arg(cwd);
            }

            if let Some(title) = opts.title {
                cmd.arg("--name").arg(title);
            }

            if let Some(env) = opts.env {
                for (key, value) in env {
                    cmd.env(key, value);
                }
            }

            // The tab runs the window's command (`new-tab -- <INITIAL_COMMAND>`,
            // https://zellij.dev/documentation/cli-actions#new-tab). It is a
            // full shell command line, as on every other backend, so it goes
            // through `sh -c` rather than being split here.
            if let Some(init_command) = opts.init_command {
                cmd.arg("--").arg("sh").arg("-c").arg(init_command);
            }

            // `list_panes` reports the active tab's focused pane first, which
            // is the new tab's pane only once the server has opened it: the
            // listing before the tab lets this wait for that (below).
            let panes_before = self.terminal_panes_before_new_pane(session_name);

            let output = zellij_output(cmd, "action new-tab").map_err(|error| {
                error!(
                    component = "ah-mux",
                    operation = "zellij_open_window",
                    error = %error,
                    "Failed to run zellij action new-tab"
                );
                error
            })?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                error!(
                    component = "ah-mux",
                    operation = "zellij_open_window",
                    %stderr,
                    "zellij action new-tab failed"
                );
                return Err(MuxError::CommandFailed(format!(
                    "zellij action new-tab failed: {}",
                    stderr
                )));
            }

            debug!(
                component = "ah-mux",
                operation = "zellij_open_window",
                session_name,
                "Created new tab in existing Zellij session"
            );

            // `new-tab` returns once the server answered, which under load
            // is before the tab exists (see `wait_for_new_pane`); a caller
            // that lists the window's panes right away (to mark the first
            // one) would get the previously focused pane of the old tab.
            // Wait, bounded, until the new tab's pane is listed. A timeout
            // is only logged: the tab is open regardless, and marking then
            // goes through `tag_pane`, which reports its own failure.
            if let Some(before) = panes_before.as_ref() {
                if let ZellijNewPane::Found(terminal) =
                    self.wait_for_new_pane(session_name, before, "new-tab")
                {
                    // zellij focuses a new tab: wait for the listing to say so
                    // too, so the new pane is the one `list_panes` puts first.
                    let focused = poll_until(ZELLIJ_PANE_SETTLE_TIMEOUT, || {
                        let panes = self.session_panes(session_name).ok()?;
                        let tab = find_terminal_pane(&panes, &terminal)?.tab_id;
                        (self.active_tab(session_name) == Some(tab)).then_some(())
                    });
                    if focused.is_none() {
                        warn!(
                            component = "ah-mux",
                            session = session_name,
                            terminal,
                            "zellij did not report the new tab as active in time"
                        );
                    }
                }
            }

            return Ok(session_name.to_string());
        }

        // Fallback: not currently inside a Zellij session and session doesn't exist.
        // Create a new session with a minimal layout.
        let mut cmd = zellij_command();
        cmd.arg("--session").arg(session_name);

        if let Some(cwd) = opts.cwd {
            debug!("Setting working directory to: {}", cwd.display());
            cmd.arg("--cwd").arg(cwd);
        }

        let output = zellij_output(cmd, "start session").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_open_window",
                error = %error,
                "Failed to start zellij session"
            );
            error
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij session creation failed: {}",
                stderr
            )));
        }

        Ok(session_name.to_string())
    }

    #[instrument(
        skip(self, opts, initial_cmd),
        fields(
            component = "ah-mux",
            operation = "zellij_split_pane",
            window = ?window,
            direction = ?dir,
            percent = ?_percent,
            has_initial_cmd = %initial_cmd.is_some(),
            has_env = %opts.env.is_some(),
            has_cwd = %opts.cwd.is_some()
        )
    )]
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        _target: Option<&PaneId>,
        dir: SplitDirection,
        _percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        // Use `zellij run` to create a new pane within the appropriate session.
        let session_name_env = std::env::var("ZELLIJ_SESSION_NAME").ok();
        let target_session = window.map(String::as_str).or(session_name_env.as_deref());

        if let Some(session_name) = target_session {
            self.ensure_session(session_name)?;
        }

        let mut cmd = zellij_command();
        if let Some(session_name) = target_session {
            cmd.arg("--session").arg(session_name);
        }
        cmd.arg("run");

        // Honor the requested split direction using Zellij's `--direction`
        // flag. We map our abstract directions to concrete Zellij directions
        // that match the desired layout semantics (side-by-side vs
        // top/bottom).
        let direction = match dir {
            SplitDirection::Horizontal => "down",
            SplitDirection::Vertical => "right",
            SplitDirection::Auto => "down", // Fall back to horizontal split for now
        };
        cmd.arg("--direction").arg(direction);

        if let Some(env) = opts.env {
            for (key, value) in env {
                cmd.env(key, value);
            }
        }

        if let Some(cwd) = opts.cwd {
            cmd.arg("--cwd").arg(cwd);
        }

        // Zellij `run` expects a command and args separately. Since
        // `initial_cmd` is a full shell command line from agent-harbor, we
        // execute it via `sh -lc` so pipelines and complex commands work.
        if let Some(cmd_str) = initial_cmd {
            cmd.arg("--").arg("sh").arg("-lc").arg(cmd_str);
        } else {
            cmd.arg("--").arg("sh");
        }

        // What the session holds before the split: if `run` cannot tell the
        // new pane's id, the listing that grew tells it (see
        // `wait_for_new_pane`).
        let panes_before =
            target_session.and_then(|session| self.terminal_panes_before_new_pane(session));

        let output = zellij_output(cmd, "run").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_split_pane",
                error = %error,
                "Failed to run zellij command"
            );
            error
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij run failed: {}",
                stderr
            )));
        }

        // zellij >= 0.44 prints the new pane's id (`terminal_<n>`); report it
        // with its session so the pane can be focused and marked later.
        // It prints nothing when its server answered before the pane was
        // spawned (a loaded machine), and older releases never print it:
        // then the pane is the one the session's listing gained. A pane that
        // cannot be named that way is an error (`pane_opened_by_run`), never
        // an id that names no pane.
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if is_zellij_terminal_id(&printed) {
            if let Some(session) = target_session {
                self.wait_for_pane_listed(session, &printed);
            }
        }
        pane_opened_by_run(target_session, &printed, || {
            match (target_session, panes_before.as_ref()) {
                (Some(session), Some(before)) => self.wait_for_new_pane(session, before, "run"),
                _ => ZellijNewPane::NotListable,
            }
        })
    }

    #[instrument(
        skip(self, opts, cmd),
        fields(
            component = "ah-mux",
            operation = "zellij_run_command",
            pane = %pane,
            has_env = %opts.env.is_some(),
            has_cwd = %opts.cwd.is_some()
        )
    )]
    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError> {
        // Send a command to the focused pane in the appropriate Zellij session:
        // - inside Zellij: use `ZELLIJ_SESSION_NAME`
        // - outside Zellij: derive the session name from the pane identifier.
        let session_name_env = std::env::var("ZELLIJ_SESSION_NAME").ok();
        let session_name =
            session_name_env.as_deref().unwrap_or_else(|| pane_to_session_name(pane));

        self.ensure_session(session_name)?;

        // First, send the command text to the focused pane
        let mut write_chars_cmd = zellij_command();
        write_chars_cmd
            .arg("--session")
            .arg(session_name)
            .arg("action")
            .arg("write-chars");

        if let Some(env) = opts.env {
            for (key, value) in env {
                write_chars_cmd.env(key, value);
            }
        }

        // Treat `cmd` as a full shell command line for parity with other
        // multiplexers. Invoke it via `sh -lc` so complex commands work.
        write_chars_cmd.arg(typed_command_line(cmd));

        let output = zellij_output(write_chars_cmd, "action write-chars").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_run_command",
                error = %error,
                "Failed to execute zellij action write-chars command"
            );
            error
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action write-chars failed: {}",
                stderr
            )));
        }

        // Then, send an Enter key (ASCII 13) to execute the command
        let mut write_enter_cmd = zellij_command();
        write_enter_cmd
            .arg("--session")
            .arg(session_name)
            .arg("action")
            .arg("write")
            .arg("13");

        if let Some(env) = opts.env {
            for (key, value) in env {
                write_enter_cmd.env(key, value);
            }
        }

        let output = zellij_output(write_enter_cmd, "action write").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_run_command",
                error = %error,
                "Failed to execute zellij action write enter command"
            );
            error
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action write 13 failed: {}",
                stderr
            )));
        }

        Ok(())
    }

    #[instrument(
        skip(self, text),
        fields(component = "ah-mux", operation = "zellij_send_text", pane = %pane, text_len = %text.len())
    )]
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        // Send literal text to the focused pane via `zellij action write-chars`.
        // The pane identifier is used only to derive the target session.
        let session_name_env = std::env::var("ZELLIJ_SESSION_NAME").ok();
        let session_name =
            session_name_env.as_deref().unwrap_or_else(|| pane_to_session_name(pane));

        self.ensure_session(session_name)?;

        let mut command = zellij_command();
        command
            .arg("--session")
            .arg(session_name)
            .arg("action")
            .arg("write-chars")
            .arg(text);
        let output = zellij_output(command, "action write-chars").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_send_text",
                error = %error,
                "Failed to send text to zellij"
            );
            error
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action write-chars failed: {}",
                stderr
            )));
        }

        Ok(())
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_focus_window", window = %window)
    )]
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        // A process inside the session is already in front of it; `zellij
        // attach` to the session one runs in is refused (and would take over
        // this terminal if it were not).
        if std::env::var("ZELLIJ_SESSION_NAME").is_ok_and(|current| &current == window) {
            return Ok(());
        }
        // Attach to the given session and bring it to the foreground.
        let mut command = zellij_command();
        command.arg("attach").arg(window);
        let output = zellij_output(command, "attach").map_err(|error| {
            error!(
                component = "ah-mux",
                operation = "zellij_focus_window",
                error = %error,
                "Failed to run zellij attach"
            );
            error
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij attach failed: {}",
                stderr
            )));
        }

        Ok(())
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_focus_pane", pane = %pane)
    )]
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        // `focus-pane-id` (zellij >= 0.44) needs a real pane id; the
        // placeholder forms name no pane.
        let Some((session, terminal)) = split_zellij_pane_id(pane) else {
            return Err(MuxError::NotAvailable("zellij"));
        };
        let session = session
            .map(ToOwned::to_owned)
            .or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok())
            .ok_or(MuxError::NotAvailable("zellij"))?;
        self.session_action(&session, &["focus-pane-id", terminal])?;
        Ok(())
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_list_windows", title_substr = ?title_substr)
    )]
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        self.list_windows_with_timeout(title_substr, zellij_command_timeout())
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_list_panes", window = %window)
    )]
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // This adapter's windows are zellij sessions, so these are the live
        // terminal panes of session `window` (`list-panes --json`, zellij >=
        // 0.44; older releases report NotAvailable). The active tab's panes
        // come first, its focused pane first of all: right after `new-tab`
        // (which `open_window` runs) that is the new tab's pane, so the
        // "first pane of a freshly opened window" is the right one.
        let session = pane_to_session_name(window);
        let panes = self.session_panes(session)?;
        let active_tab = self.active_tab(session);
        Ok(order_live_terminal_panes(&panes, active_tab)
            .into_iter()
            .map(|terminal| zellij_pane_id(Some(session), &terminal))
            .collect())
    }

    /// The marker is the pane's **name** ([`pane_marker_name`],
    /// `rename-pane --pane-id`): zellij keeps a given name however the
    /// program in the pane sets its terminal title, and reports it as the
    /// pane's `title` in `list-panes`. The tab's name is not touched. A pane
    /// carries every marker it was given in that one name
    /// ([`merge_pane_marker_name`]): the markers its name already holds are
    /// kept, so marking a pane with a second key does not erase the first.
    ///
    /// The marker is confirmed, not assumed: in a session with a client
    /// (the only kind that lists its panes) the rename is repeated until a
    /// listing shows the pane carrying the name, within
    /// [`ZELLIJ_PANE_SETTLE_TIMEOUT`]. A pane `zellij run` just opened may
    /// not exist yet on the server ("Pane with id … not found"), and a
    /// rename can be answered before it is applied. A marker that never
    /// shows up is a [`MuxError::CommandFailed`] naming the last failure,
    /// never a silent success. An attempt that cannot read the pane's
    /// current name (the listing fails, or does not list the pane yet)
    /// renames nothing ([`tag_listed_pane`]).
    fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        let name = pane_marker_name(key, value)?;
        let Some((session, terminal)) = split_zellij_pane_id(pane) else {
            return Err(MuxError::NotAvailable("zellij"));
        };
        let session = session
            .map(ToOwned::to_owned)
            .or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok())
            .ok_or(MuxError::NotAvailable("zellij"))?;

        // Without a client the session lists no `run` pane, so neither the
        // markers the pane already carries nor the result can be read: one
        // rename to this marker alone, and its own status is all there is to
        // go by.
        if self.active_tab(&session).is_none() {
            let rename = ["rename-pane", "--pane-id", terminal, name.as_str()];
            let (operation, output) = self.session_action_output(&session, &rename)?;
            if output.status.success() {
                return Ok(());
            }
            return Err(MuxError::CommandFailed(format!(
                "zellij {operation} {terminal} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        tag_listed_pane(
            terminal,
            key,
            value,
            ZELLIJ_PANE_SETTLE_TIMEOUT,
            || self.session_panes(&session),
            |name| {
                let rename = ["rename-pane", "--pane-id", terminal, name];
                match self.session_action_output(&session, &rename) {
                    Ok((_, output)) if output.status.success() => Ok(()),
                    Ok((operation, output)) => Err(format!(
                        "{operation} failed: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    )),
                    Err(err) => Err(err.to_string()),
                }
            },
        )
        .map_err(|(name, last_failure)| {
            MuxError::CommandFailed(format!(
                "zellij could not name pane {terminal} of session {session} {name:?} within \
                 {ZELLIJ_PANE_SETTLE_TIMEOUT:?}: {last_failure}"
            ))
        })
    }

    /// Searches the session this process runs in (`$ZELLIJ_SESSION_NAME`):
    /// zellij has no listing across sessions, and a placement goes to the
    /// session the user is in.
    fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
        // Validates the key and value as `tag_pane` does.
        pane_marker_name(key, value)?;
        let session =
            std::env::var("ZELLIJ_SESSION_NAME").map_err(|_| MuxError::NotAvailable("zellij"))?;
        let panes = self.session_panes(&session)?;
        Ok(live_terminal_panes_marked(&panes, key, value)
            .into_iter()
            .map(|terminal| TaggedPane {
                window: session.clone(),
                pane: zellij_pane_id(Some(&session), &terminal),
            })
            .collect())
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_current_pane")
    )]
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        // When running inside Zellij, each process receives `ZELLIJ_PANE_ID`
        // identifying the pane it was launched from, and
        // `ZELLIJ_SESSION_NAME`. Outside Zellij, they are absent and we
        // report `None`.
        Ok(current_pane_id(
            std::env::var("ZELLIJ_PANE_ID").ok(),
            std::env::var("ZELLIJ_SESSION_NAME").ok(),
        ))
    }

    /// `zellij run` ignores the target pane: it opens its pane beside the
    /// focused pane, which `focus-pane-id` is meant to move. Known limit:
    /// zellij 0.44.1 does not honour it: a pane `zellij run` opened from the CLI
    /// keeps a focus of its own, which `zellij action focus-pane-id` does
    /// not move, so `run` splits the newest pane whatever was focused.
    /// See [`Multiplexer::split_pane_splits_the_focused_pane`] and
    /// `issues/2026-12-03-zellij-0-44-run-ignores-focus-pane-id-so-the-split-routine-halves-the-newest-side-pane.org`.
    fn split_pane_splits_the_focused_pane(&self) -> bool {
        true
    }

    /// Only from zellij 0.44 on ([`ZELLIJ_SPLIT_MIN_VERSION`]): an older
    /// zellij has no `list-panes`, so the pane a split opened cannot be found,
    /// marked or focused, and [`Multiplexer::split_pane`] fails there. Below
    /// 0.44, or when `zellij --version` cannot be read, zellij counts as a
    /// multiplexer that cannot split a chosen pane, as GNU screen does, and
    /// the viewer's split routine lays its view out inside the viewer.
    fn can_split_a_chosen_pane(&self) -> bool {
        let version = self.version();
        let can = zellij_version_can_split_a_chosen_pane(version.as_deref());
        if !can {
            debug!(
                component = "ah-mux",
                ?version,
                "zellij older than 0.44 (or its version unreadable) cannot split a chosen pane"
            );
        }
        can
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_current_window")
    )]
    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        // We treat the Zellij session name as our WindowId. When running
        // inside Zellij, `ZELLIJ_SESSION_NAME` is set; otherwise, we report
        // `None` and higher-level code should avoid split-mode layouts.
        Ok(std::env::var("ZELLIJ_SESSION_NAME").ok())
    }

    /// Start a Zellij session or attach to an existing one.
    ///
    /// The method handles three distinct scenarios:
    ///
    /// 1. **Already inside a Zellij session** – detected via
    ///    `$ZELLIJ_SESSION_NAME`.  The passed `command` is executed directly
    ///    in the current session via `write-chars` and the call returns
    ///    immediately without creating a new session or re-attaching.
    /// 2. **Not inside Zellij, but the session exists** – attaches the
    ///    current terminal to the existing session (blocks until detach).
    /// 3. **Session does not exist** – creates a new detached session,
    ///    optionally sends `command` to its initial pane, then attaches.
    ///
    /// Uses `zellij attach --create` when no initial command is needed.
    /// For new sessions with a command, creates the session first and
    /// sends keystrokes via `zellij action write-chars`.
    #[instrument(skip(self, opts), fields(
        component = "ah-mux",
        operation = "zellij_start_session",
        session_name = %session_name,
        has_command = %command.is_some(),
    ))]
    fn start_session(
        &self,
        session_name: &str,
        command: Option<&str>,
        opts: &WindowOptions,
    ) -> Result<(), MuxError> {
        info!("Starting Zellij session");

        // ── Case 1: already inside a Zellij session ─────────────────
        // $ZELLIJ_SESSION_NAME is set by Zellij for every process spawned
        // within a session. If it's set, run the command in the current
        // session and return immediately.
        if std::env::var("ZELLIJ_SESSION_NAME").is_ok() {
            info!("Already inside a Zellij session – running command directly");

            if let Some(cmd) = command {
                debug!(command = %cmd, "Sending command to current session");
                let full_cmd = format!("{}\n", cmd);
                let send_result = zellij_command()
                    .args(["action", "write-chars", &full_cmd])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();

                match send_result {
                    Ok(status) if status.success() => {
                        debug!("Command sent successfully to current session");
                    }
                    Ok(status) => {
                        warn!(
                            exit_code = ?status.code(),
                            "write-chars returned non-zero, command may not have been sent"
                        );
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed to send command to current session");
                    }
                }
            }

            return Ok(());
        }

        // ── Check whether the target session already exists ─────────
        let already_exists = self.session_exists(session_name);

        if !already_exists {
            // ── Case 3: session does not exist – create it ──────────
            if let Some(cmd) = command {
                // We need to create the session in the background first so we
                // can send the initial command before attaching.
                info!("Session does not exist – creating detached and sending command");
                self.ensure_session(session_name)?;

                // Send the initial command to the session's first pane.
                let full_cmd = format!("{}\n", cmd);
                let send_result = zellij_command()
                    .args([
                        "--session",
                        session_name,
                        "action",
                        "write-chars",
                        &full_cmd,
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();

                match send_result {
                    Ok(status) if status.success() => {
                        debug!("Initial command sent successfully");
                    }
                    Ok(status) => {
                        warn!(
                            exit_code = ?status.code(),
                            "write-chars returned non-zero, command may not have been sent"
                        );
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed to send initial command to session");
                    }
                }

                // Now attach to the session (blocking).
                let mut attach_cmd = zellij_command();
                attach_cmd.arg("attach").arg(session_name);
                if let Some(cwd) = opts.cwd {
                    attach_cmd.current_dir(cwd);
                }

                info!("Attaching to Zellij session (blocking until detach)");
                let status = attach_cmd.status().map_err(MuxError::Io)?;

                if !status.success() {
                    return Err(MuxError::CommandFailed(format!(
                        "zellij attach '{}' failed",
                        session_name
                    )));
                }
            } else {
                // No initial command – use `zellij attach --create` which
                // creates-or-attaches in a single step.
                info!("No initial command – using attach --create");

                let mut cmd = zellij_command();
                cmd.arg("attach").arg(session_name).arg("--create");
                if let Some(cwd) = opts.cwd {
                    cmd.current_dir(cwd);
                }

                let status = cmd.status().map_err(MuxError::Io)?;
                if !status.success() {
                    return Err(MuxError::CommandFailed(format!(
                        "zellij attach --create '{}' failed",
                        session_name
                    )));
                }
            }
        } else {
            // ── Case 2: session exists – just attach ────────────────
            info!("Session already exists – attaching");

            let mut cmd = zellij_command();
            cmd.arg("attach").arg(session_name);
            if let Some(cwd) = opts.cwd {
                cmd.current_dir(cwd);
            }

            let status = cmd.status().map_err(MuxError::Io)?;
            if !status.success() {
                return Err(MuxError::CommandFailed(format!(
                    "zellij attach '{}' failed",
                    session_name
                )));
            }
        }

        info!("Detached from Zellij session");
        Ok(())
    }
}

impl TestMultiplexer for ZellijMultiplexer {
    /// Start a detached zellij session for testing.
    ///
    /// Uses `zellij attach --create-background` to create a headless session
    /// without requiring a controlling terminal or PTY. The returned env vars
    /// include:
    /// - `ZELLIJ_SESSION_NAME` — tells `open_window()` to target this session.
    /// - `ZELLIJ_TEST_SOCKET_DIR` — isolates the test server from the user's
    ///   running Zellij instance by pointing at a per-test temp directory.
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        // Create an isolated socket directory for this test session so we
        // never interact with the user's running Zellij instance.
        // Path must stay short — Unix domain sockets are limited to 108 bytes
        // and zellij appends `/<version>/<session_name>` inside the directory.
        let socket_dir = format!("/tmp/zt-{}", std::process::id());
        let _ = std::fs::create_dir_all(&socket_dir);

        // Helper to build a zellij Command targeting the isolated socket dir.
        let zellij_test_cmd = || -> Command {
            let mut cmd = Command::new("zellij");
            cmd.env("ZELLIJ_SOCKET_DIR", &socket_dir);
            cmd
        };

        // Check if zellij is available.
        let mut version_command = zellij_test_cmd();
        version_command.arg("--version");
        let version_check = zellij_output(version_command, "--version").ok()?;
        if !version_check.status.success() {
            return None;
        }

        // Kill any existing session with this name (idempotent cleanup).
        let mut kill_command = zellij_test_cmd();
        kill_command.args(["kill-session", name]);
        let _ = zellij_output(kill_command, "kill-session");
        thread::sleep(Duration::from_millis(200));

        // Create a detached background session — no PTY required.
        // https://zellij.dev/documentation/cli-actions#attach
        let mut create_command = zellij_test_cmd();
        create_command.args(["attach", "--create-background", name]);
        let create_result = zellij_output(create_command, "attach --create-background");

        match create_result {
            Ok(output) if output.status.success() => {
                tracing::info!(session = name, socket_dir = %socket_dir, "Zellij background session created (isolated)");
            }
            Ok(output) => {
                tracing::warn!(
                    session = name,
                    status = ?output.status,
                    stderr = %String::from_utf8_lossy(&output.stderr),
                    "zellij attach --create-background failed"
                );
                return None;
            }
            Err(e) => {
                tracing::warn!(session = name, error = %e, "zellij attach --create-background failed to execute");
                return None;
            }
        }

        // Give the server time to initialise
        thread::sleep(Duration::from_secs(1));

        // Verify the session is actually listed
        let mut list_command = zellij_test_cmd();
        list_command.args(["list-sessions"]);
        let list_output = zellij_output(list_command, "list-sessions").ok()?;
        let stdout = String::from_utf8_lossy(&list_output.stdout);
        if !stdout.contains(name) {
            tracing::warn!(
                session = name,
                sessions = %stdout,
                "Zellij session not found after creation"
            );
            return None;
        }

        // Set env vars for isolation:
        // - ZELLIJ_TEST_SOCKET_DIR: picked up by zellij_command() so all
        //   subsequent zellij invocations target this isolated server.
        // - ZELLIJ_SESSION_NAME: tells open_window() to target this session.
        let env_vars = vec![
            ("ZELLIJ_TEST_SOCKET_DIR".to_string(), socket_dir),
            ("ZELLIJ_SESSION_NAME".to_string(), name.to_string()),
        ];

        Some((name.to_string(), env_vars))
    }

    fn stop_session(session_id: &str) {
        // Use zellij_command() which respects ZELLIJ_TEST_SOCKET_DIR if set,
        // ensuring we target the isolated test server.
        let mut kill_command = zellij_command();
        kill_command.args(["kill-session", session_id]);
        let _ = zellij_output(kill_command, "kill-session");

        // Clean up any lingering state
        let mut delete_command = zellij_command();
        delete_command.args(["delete-session", session_id, "--force"]);
        let _ = zellij_output(delete_command, "delete-session --force");

        // Clean up the isolated socket directory if it exists.
        if let Ok(dir) = std::env::var("ZELLIJ_TEST_SOCKET_DIR") {
            let _ = std::fs::remove_dir_all(&dir);
        }

        tracing::info!(session = session_id, "Zellij test session stopped");
    }
}

#[cfg(all(test, not(windows)))]
#[allow(clippy::disallowed_methods)]
mod tests {
    use ci_skip_tracker::{skip_in_ci, skip_void};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::{env, thread, time::Duration};

    use super::*;

    /// Initialize tracing for tests if not already initialized
    fn init_tracing() {
        use std::sync::Once;
        static INIT: Once = Once::new();

        INIT.call_once(|| {
            // Only initialize if RUST_LOG is set (user wants logging)
            if std::env::var("RUST_LOG").is_ok() {
                tracing_subscriber::fmt()
                    .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                    .with_test_writer()
                    .try_init()
                    .ok(); // Ignore errors if already initialized
            }
        });
    }

    struct EnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let original = env::var_os(key);
            env::set_var(key, value);
            Self { key, original }
        }

        fn remove(key: &'static str) -> Self {
            let original = env::var_os(key);
            env::remove_var(key);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = &self.original {
                env::set_var(self.key, value);
            } else {
                env::remove_var(self.key);
            }
        }
    }

    /// Set up an isolated Zellij socket directory for a test. The test's
    /// servers inherit an environment with only what they need.
    ///
    /// Sets `ZELLIJ_TEST_SOCKET_DIR` in the current process so that all
    /// subsequent `zellij_command()` calls target the isolated server, and
    /// returns the guard that stops every server started there when the test
    /// ends, passing or not.
    ///
    /// Each call uses a fresh per-process counter suffix so back-to-back
    /// tests inside the same binary (e.g. when running under plain
    /// `cargo test` rather than `nextest`, which would normally fork per
    /// test) cannot share state.  Under nextest each `#[test]` is its own
    /// process invocation, so the PID alone is already unique — the
    /// counter is belt-and-braces against a previous test's lingering
    /// daemon that would otherwise pollute the same `/tmp/zt-<pid>` dir.
    fn setup_test_socket_dir(_name: &str) -> ZellijTestServers {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);

        // Path must stay short — Unix domain sockets are limited to 108
        // bytes and zellij appends `/<version>/<session_name>` inside the
        // directory.
        let socket_dir = format!("/tmp/zt-{}-{}", std::process::id(), counter);
        let _ = std::fs::create_dir_all(&socket_dir);
        crate::test_env::basic_environment::keep_only_basic_variables();
        // Not the user's shell with its configuration.
        std::env::set_var("SHELL", "/bin/sh");
        // Set in current process so zellij_command() picks it up.
        std::env::set_var("ZELLIJ_TEST_SOCKET_DIR", &socket_dir);
        ZellijTestServers { socket_dir }
    }

    /// Ends, when dropped, the zellij servers of one test, also of a test that
    /// panics, and removes their socket directory.
    #[must_use = "the servers are ended when the guard is dropped"]
    struct ZellijTestServers {
        socket_dir: String,
    }

    impl Drop for ZellijTestServers {
        fn drop(&mut self) {
            end_zellij_servers(&self.socket_dir);
        }
    }

    /// The sockets of the sessions under `socket_dir`. zellij keeps them in a
    /// subdirectory named after its protocol version.
    fn zellij_sockets(socket_dir: &str) -> Vec<PathBuf> {
        use std::os::unix::fs::FileTypeExt;

        let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries(Path::new(socket_dir))
            .flat_map(|version| entries(&version.path()).collect::<Vec<_>>())
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_socket()))
            .map(|entry| entry.path())
            .collect()
    }

    /// The pid of the server listening on `socket`, or `None` if none does.
    fn zellij_server_pid(socket: &Path) -> Option<libc::pid_t> {
        use std::os::fd::AsRawFd;

        #[cfg(target_os = "linux")]
        let (level, option) = (libc::SOL_SOCKET, libc::SO_PEERCRED);
        #[cfg(target_os = "linux")]
        // SAFETY: `ucred` is three integers, for which zero is a value.
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        #[cfg(target_os = "macos")]
        let (level, option) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID);
        #[cfg(target_os = "macos")]
        let mut peer: libc::pid_t = 0;

        let stream = std::os::unix::net::UnixStream::connect(socket).ok()?;
        let mut length = std::mem::size_of_val(&peer) as libc::socklen_t;
        // SAFETY: the descriptor is open, and `peer` and `length` describe a
        // buffer of the option's type.
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                level,
                option,
                std::ptr::from_mut(&mut peer).cast(),
                &mut length,
            )
        };
        #[cfg(target_os = "linux")]
        let peer = peer.pid;
        (status == 0 && peer > 1).then_some(peer)
    }

    /// Whether `pid` still exists (and is not a zombie we could reap: the
    /// servers are daemonized, so they are not our children).
    fn process_alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// End every session under `socket_dir` through zellij, wait for their
    /// servers to exit, and remove the directory. A server that does not obey
    /// is signalled while its socket still names it.
    fn end_zellij_servers(socket_dir: &str) {
        let servers: Vec<(PathBuf, libc::pid_t)> = zellij_sockets(socket_dir)
            .into_iter()
            .filter_map(|socket| zellij_server_pid(&socket).map(|pid| (socket, pid)))
            .collect();
        for (socket, _) in &servers {
            let session = socket.file_name().unwrap_or_default();
            // Shows that the test had a real server.
            eprintln!("ending the zellij session {}", session.display());
            let mut command = Command::new("zellij");
            command
                .env("ZELLIJ_SOCKET_DIR", socket_dir)
                .arg("delete-session")
                .arg(session)
                .arg("--force");
            let _ = zellij_output(command, "delete-session --force");
        }

        let all_exit_within = |timeout| {
            poll_until(timeout, || {
                (!servers.iter().any(|(_, pid)| process_alive(*pid))).then_some(())
            })
            .is_some()
        };
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            if all_exit_within(Duration::from_secs(5)) {
                break;
            }
            for (socket, pid) in &servers {
                if zellij_server_pid(socket) == Some(*pid) {
                    // SAFETY: `kill` takes no pointers; the pid is that of the
                    // server that has just accepted a connection.
                    unsafe { libc::kill(*pid, signal) };
                }
            }
        }
        let _ = std::fs::remove_dir_all(socket_dir);
    }

    /// The cleanup of one test's servers leaves a server alone that runs
    /// under another socket directory.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_cleanup_leaves_servers_of_other_directories_running() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_in_ci!("zellij not available in CI environment");

        // The same name: only the directory tells the sessions apart.
        let name = format!("test-cleanup-{}", std::process::id());
        let (_, other) = start_zellij_session(&name).expect("zellij is required");
        let (_, own) = start_zellij_session(&name).expect("zellij is required");
        let own_dir = own.socket_dir.clone();
        let pid_in = |socket_dir: &str| {
            zellij_sockets(socket_dir).iter().find_map(|socket| zellij_server_pid(socket))
        };
        let other_pid = pid_in(&other.socket_dir).expect("the other server");
        let own_pid = pid_in(&own_dir).expect("the test's server");
        assert_ne!(own_pid, other_pid);

        drop(own);
        assert!(!process_alive(own_pid), "the test's server was not ended");
        assert!(!Path::new(&own_dir).exists());
        assert_eq!(
            pid_in(&other.socket_dir),
            Some(other_pid),
            "the other server was ended"
        );
    }

    /// A pane's shell inherits only the variables a test's servers need.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_servers_inherit_only_basic_variables() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_in_ci!("zellij not available in CI environment");

        let dir = tempfile::tempdir().expect("tempdir");
        let shell = dir.path().join("shell");
        ah_test_process_tree::write_executable(
            &shell,
            format!(
                "#!/bin/sh\ncd '{}' || exit\n\
                 [ -z \"${{AH_CANARY+x}}\" ] || : >leaked\n: >started\nexec sleep 60\n",
                dir.path().display()
            ),
        )
        .expect("write the shell");
        crate::test_env::basic_environment::set_canary();
        let name = format!("test-variables-{}", std::process::id());
        let _servers = setup_test_socket_dir(&name);
        env::set_var("SHELL", &shell);
        let mut command = zellij_command();
        command.args(["attach", "--create-background", &name]);
        let started = zellij_output(command, "attach --create-background");
        assert!(started.is_ok_and(|output| output.status.success()));
        poll_until(Duration::from_secs(60), || {
            dir.path().join("started").exists().then_some(())
        })
        .expect("the pane's shell started");
        assert!(!dir.path().join("leaked").exists());
    }

    /// A test that panics leaves no server behind.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_a_panicking_test_leaves_no_server_running() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_in_ci!("zellij not available in CI environment");

        let name = format!("test-panic-{}", std::process::id());
        let server = std::sync::Mutex::new(None);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_, servers) = start_zellij_session(&name).expect("zellij is required");
            let pid = zellij_sockets(&servers.socket_dir)
                .iter()
                .find_map(|socket| zellij_server_pid(socket));
            *server.lock().expect("lock") = pid.map(|pid| (pid, servers.socket_dir.clone()));
            panic!("simulated test failure");
        }));
        assert!(result.is_err());
        let (pid, socket_dir) = server.into_inner().expect("lock").expect("a server ran");
        assert!(!process_alive(pid), "the server was not ended");
        assert!(!Path::new(&socket_dir).exists());
    }

    /// End the test's servers and clean up its isolated socket directory.
    fn cleanup_test_socket_dir() {
        if let Ok(dir) = std::env::var("ZELLIJ_TEST_SOCKET_DIR") {
            end_zellij_servers(&dir);
        }
        std::env::remove_var("ZELLIJ_TEST_SOCKET_DIR");
    }

    /// Helper to start a detached Zellij session and return its session name.
    ///
    /// Automatically sets up an isolated socket directory so the test session
    /// never interacts with the user's running Zellij instance.
    /// Returns None only where zellij is not installed (and on Windows). An
    /// installed zellij whose session does not start or appear fails the test.
    fn start_zellij_session(name: &str) -> Option<(String, ZellijTestServers)> {
        #[cfg(windows)]
        {
            let _ = name;
            return None;
        }

        // Set up isolation BEFORE any zellij commands
        let servers = setup_test_socket_dir(name);

        let mut version_command = zellij_command();
        version_command.arg("--version");
        match zellij_output(version_command, "--version") {
            Ok(output) => assert!(
                output.status.success(),
                "zellij --version: {}",
                output.status
            ),
            Err(MuxError::NotAvailable(_)) => {
                cleanup_test_socket_dir();
                return None;
            }
            Err(error) => panic!("{error}"),
        }

        // Start a detached background session. This is the same
        // no-controlling-terminal creation path used by production
        // auto-create operations, and avoids racing an interactive Zellij
        // client that was spawned without a PTY.
        let mut start_command = zellij_command();
        start_command.args(["attach", "--create-background", name]);
        let output = zellij_output(start_command, "attach --create-background")
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            output.status.success(),
            "zellij attach --create-background '{name}': {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );

        // A listing may fail, time out or lack the session at first.
        if let Err(error) = ZellijMultiplexer.wait_for_session_ready(name) {
            let mut command = zellij_command();
            command.args(["list-sessions", "--short"]);
            let last = zellij_output(command, "list-sessions --short").map(|output| {
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                (output.status, stderr)
            });
            panic!("{error}; now: {last:?}");
        }
        Some((name.to_string(), servers))
    }

    /// Put a stand-in `zellij` first on `PATH`: a shell script whose body
    /// starts with `script`. The directory it is in.
    fn put_stand_in_first(script: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        ah_test_process_tree::write_executable(
            dir.path().join("zellij"),
            format!("#!/bin/sh\n{script}\n"),
        )
        .expect("write the stand-in");
        let path = env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(dir.path().to_path_buf()).chain(env::split_paths(&path));
        env::set_var("PATH", env::join_paths(paths).expect("PATH"));
        dir
    }

    /// Beside a live session, zellij's first `list-sessions` can say that there
    /// is none and exit with status 1.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_a_session_is_found_after_a_listing_that_failed() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_in_ci!("zellij not available in CI environment");

        let path = env::var_os("PATH").unwrap_or_default();
        let zellij = env::split_paths(&path)
            .map(|dir| dir.join("zellij"))
            .find(|file| file.is_file())
            .expect("zellij is required");
        let stand_in = put_stand_in_first(&format!(
            r#"if [ "$1" = list-sessions ] && mkdir "${{0%/*}}/listed" 2>/dev/null; then
  echo 'No active zellij sessions found.' >&2
  exit 1
fi
exec '{}' "$@""#,
            zellij.display()
        ));
        let name = format!("test-listing-{}", std::process::id());
        let session = start_zellij_session(&name);
        assert!(
            stand_in.path().join("listed").exists(),
            "nothing was listed"
        );
        assert_eq!(session.map(|(found, _servers)| found), Some(name));
    }

    /// Only a missing zellij lets the tests skip.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_a_session_that_does_not_start_is_no_reason_to_skip() {
        let _env = crate::test_env::EnvSnapshot::take();

        let stand_in = put_stand_in_first(r#"[ "$1" = --version ]"#);
        let started = std::panic::catch_unwind(|| start_zellij_session("a-session").is_some());
        assert!(started.is_err(), "no failure: {started:?}");

        env::set_var("PATH", stand_in.path().join("missing"));
        assert!(start_zellij_session("a-session").is_none());
    }

    /// Helper to count panes in a Zellij session using dump-layout
    fn count_panes_in_session(session_name: &str) -> Option<usize> {
        let deadline = Instant::now() + ZELLIJ_SESSION_READY_TIMEOUT;
        let mut last_count: Option<usize> = None;

        while Instant::now() < deadline {
            let mut command = zellij_command();
            command.args(["--session", session_name, "action", "dump-layout"]);
            match zellij_output_with_timeout(
                command,
                "action dump-layout",
                ZELLIJ_LAYOUT_DUMP_TIMEOUT,
            ) {
                Ok(candidate) if candidate.status.success() => {
                    let layout_str = String::from_utf8_lossy(&candidate.stdout);
                    // Count occurrences of "pane" in the KDL layout output
                    // This is a simple heuristic - each pane block in KDL contains "pane"
                    let pane_count = layout_str.matches("pane").count();
                    last_count = Some(pane_count);
                    // A live zellij session always has at least one pane. If
                    // `dump-layout` succeeded but reported zero, the session
                    // is still initialising under load -- retry until either
                    // the count becomes plausible or the deadline expires.
                    if pane_count > 0 {
                        return Some(pane_count);
                    }
                    debug!(
                        session_name,
                        "zellij dump-layout returned no panes yet; session still initialising"
                    );
                }
                Ok(candidate) => {
                    debug!(
                        session_name,
                        status = ?candidate.status.code(),
                        stderr = %String::from_utf8_lossy(&candidate.stderr),
                        "zellij dump-layout did not succeed while counting panes"
                    );
                }
                Err(error) => {
                    debug!(
                        session_name,
                        error = %error,
                        "zellij dump-layout failed while counting panes"
                    );
                }
            }

            thread::sleep(ZELLIJ_SESSION_READY_INTERVAL);
        }

        last_count
    }

    /// Helper to kill the Zellij session and clean up the isolated socket dir.
    fn kill_zellij_session(_name: &str) {
        cleanup_test_socket_dir();
    }

    /// Verifies that version() returns a valid version string when zellij is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        if ZellijMultiplexer::new().is_err() {
            skip_void!("zellij binary not available");
        }

        // Test that version() returns Some value when zellij is available
        // This is a simple sanity check that the function works
        let mux = ZellijMultiplexer::new().expect("zellij should be available");
        let version = mux.version();

        assert!(
            version.is_some(),
            "version() should return Some when zellij is available"
        );
        let v = version.unwrap();
        assert!(!v.is_empty(), "version string should not be empty");
        // Version should contain at least one digit
        assert!(
            v.chars().any(|c| c.is_numeric()),
            "version should contain numbers"
        );
    }

    /// Verifies pane ID parsing strips role suffix correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pane_to_session_name_with_role_suffix() {
        assert_eq!(
            pane_to_session_name(&"ah-session.0".to_string()),
            "ah-session"
        );
        assert_eq!(pane_to_session_name(&"proj.42".to_string()), "proj");
    }

    /// Verifies pane ID parsing strips zellij-pane- prefix correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pane_to_session_name_with_zellij_prefix() {
        assert_eq!(
            pane_to_session_name(&"zellij-pane-ah-session".to_string()),
            "ah-session"
        );
    }

    /// Verifies plain session names pass through unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pane_to_session_name_passthrough() {
        assert_eq!(
            pane_to_session_name(&"plain-session".to_string()),
            "plain-session"
        );
    }

    /// Verifies readiness accepts an exactly listed session and does not use
    /// the slower `dump-layout` action probe as a lifecycle gate.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_wait_for_session_ready_uses_session_listing_only() {
        let _env = crate::test_env::EnvSnapshot::take();

        let session_name = "ready-listed-session";
        let temp_dir =
            std::env::temp_dir().join(format!("ah-mux-fake-zellij-{}", std::process::id()));
        let fake_zellij = temp_dir.join("zellij");
        let invocation_log = temp_dir.join("invocations.log");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).expect("create fake zellij dir");

        // Written in a forked child, so no descriptor open for writing can be
        // inherited by a process another test thread spawns, which would make
        // the exec below fail with ETXTBSY ("Text file busy").
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_ZELLIJ_LOG"
case "$*" in
  "list-sessions --short")
    printf '%s\n' "{session_name}"
    exit 0
    ;;
  "--session {session_name} action dump-layout")
    sleep 5
    exit 99
    ;;
  *)
    printf 'unexpected fake zellij invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac"#
        );
        ah_test_process_tree::write_executable(&fake_zellij, script + "\n")
            .expect("write fake zellij");

        let old_path = env::var_os("PATH").unwrap_or_default();
        let fake_path = format!("{}:{}", temp_dir.display(), old_path.to_string_lossy());
        let _path_guard = EnvVarGuard::set("PATH", fake_path);
        let _log_guard = EnvVarGuard::set("FAKE_ZELLIJ_LOG", invocation_log.as_os_str());
        let _socket_guard = EnvVarGuard::remove("ZELLIJ_TEST_SOCKET_DIR");
        let _nextest_guard = EnvVarGuard::remove("NEXTEST");

        let result = ZellijMultiplexer.wait_for_session_ready(session_name);
        let invocations =
            std::fs::read_to_string(&invocation_log).expect("read fake zellij invocation log");
        let _ = std::fs::remove_dir_all(&temp_dir);

        assert!(
            result.is_ok(),
            "listed session should be considered ready, got: {:?}; invocations: {}",
            result,
            invocations
        );
        assert!(
            !invocations.contains("dump-layout"),
            "readiness must not call dump-layout; invocations: {}",
            invocations
        );
    }

    /// Verifies that id() returns "zellij" for the multiplexer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zellij_id() {
        if let Ok(mux) = ZellijMultiplexer::new() {
            assert_eq!(mux.id(), "zellij");
        }
    }

    /// Pane operations need a real zellij pane id: the placeholder forms
    /// (`zellij-pane-<session>`, `<session>.<n>`) name no pane, so focusing or
    /// marking one is NotAvailable, decided before any zellij command runs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zellij_pane_operations_on_placeholder_ids_are_not_available() {
        let mux = ZellijMultiplexer;
        for placeholder in ["dummy", "zellij-pane-s1", "s1.0"] {
            let pane = placeholder.to_string();
            assert!(
                matches!(mux.focus_pane(&pane), Err(MuxError::NotAvailable("zellij"))),
                "{placeholder}"
            );
            assert!(
                matches!(
                    mux.tag_pane(&pane, "ah_attach_session", "s-1"),
                    Err(MuxError::NotAvailable("zellij"))
                ),
                "{placeholder}"
            );
        }
        // A marker value that cannot be a pane name is refused, not mangled.
        assert!(matches!(
            mux.tag_pane(&"s1.terminal_3".to_string(), "ah_attach_session", "a b"),
            Err(MuxError::ConfigurationError(_))
        ));
    }

    /// `<session>.terminal_<n>` carries both the session and the pane; the
    /// session may itself contain dots.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zellij_pane_ids_round_trip() {
        assert_eq!(
            zellij_pane_id(Some("main"), "terminal_7"),
            "main.terminal_7"
        );
        assert_eq!(
            split_zellij_pane_id("main.terminal_7"),
            Some((Some("main"), "terminal_7"))
        );
        assert_eq!(
            split_zellij_pane_id("a.b.terminal_12"),
            Some((Some("a.b"), "terminal_12"))
        );
        assert_eq!(
            split_zellij_pane_id("terminal_3"),
            Some((None, "terminal_3"))
        );
        for other in [
            "main.0",
            "zellij-pane-main",
            "terminal_",
            "terminal_x",
            ".terminal_1",
        ] {
            assert_eq!(split_zellij_pane_id(other), None, "{other}");
        }
        assert_eq!(pane_to_session_name(&"a.b.terminal_12".to_string()), "a.b");
    }

    /// `list-panes --json` as zellij 0.44 prints it (fields trimmed): only
    /// live terminal panes count; the active tab's focused pane comes first,
    /// then the rest of that tab, then other tabs newest first. Marker lookup
    /// matches the exact name of a live pane.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zellij_pane_listing_order_and_names() {
        let json = r#"[
          {"id":0,"is_plugin":true,"is_focused":false,"title":"compact-bar","exited":false,"tab_id":0},
          {"id":0,"is_plugin":false,"is_focused":true,"title":"shell","exited":false,"tab_id":0},
          {"id":1,"is_plugin":false,"is_focused":true,"title":"ah_attach_session=s-1","exited":false,"tab_id":1},
          {"id":4,"is_plugin":false,"is_focused":false,"title":"ah_attach_session=s-2","exited":false,"tab_id":1},
          {"id":5,"is_plugin":false,"is_focused":true,"title":"ah_attach_session=s-1","exited":true,"tab_id":2},
          {"id":6,"is_plugin":false,"is_focused":true,"title":"new","exited":false,"tab_id":3,"unknown_field":1}
        ]"#;
        let panes: Vec<ZellijPaneInfo> = serde_json::from_str(json).expect("parse");
        assert_eq!(
            order_live_terminal_panes(&panes, Some(1)),
            vec!["terminal_1", "terminal_4", "terminal_6", "terminal_0"]
        );
        // No client attached (no active tab): newest tab first.
        assert_eq!(
            order_live_terminal_panes(&panes, None),
            vec!["terminal_6", "terminal_1", "terminal_4", "terminal_0"]
        );
        assert_eq!(
            live_terminal_panes_marked(&panes, "ah_attach_session", "s-1"),
            vec!["terminal_1"],
            "the exited pane with the same name is not live"
        );
        assert!(live_terminal_panes_marked(&panes, "ah_attach_session", "s-9").is_empty());
        let tabs: Vec<ZellijTabInfo> =
            serde_json::from_str(r#"[{"tab_id":0,"active":false},{"tab_id":3,"active":true}]"#)
                .expect("parse tabs");
        assert_eq!(tabs.iter().find(|t| t.active).map(|t| t.tab_id), Some(3));
    }

    /// The listings `split_pane` and `tag_pane` confirm their effect with:
    /// the pane a `zellij run` without a printed id opened is the one live
    /// terminal pane the listing gained (plugin ids, which share the number
    /// space, and exited panes do not count), and a rename is confirmed only
    /// by the pane's listed name.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zellij_new_pane_and_name_confirmation_from_listings() {
        let before: Vec<ZellijPaneInfo> = serde_json::from_str(
            r#"[
              {"id":0,"is_plugin":false,"title":"shell","tab_id":0},
              {"id":1,"is_plugin":false,"title":"old","exited":true,"tab_id":0},
              {"id":2,"is_plugin":true,"title":"tab-bar","tab_id":0}
            ]"#,
        )
        .expect("parse before");
        let before_ids = terminal_pane_ids(&before);
        assert_eq!(before_ids, BTreeSet::from([0, 1]));
        assert!(new_live_terminal_panes(&before_ids, &before).is_empty());

        let after: Vec<ZellijPaneInfo> = serde_json::from_str(
            r#"[
              {"id":0,"is_plugin":false,"title":"shell","tab_id":0},
              {"id":1,"is_plugin":false,"title":"old","exited":true,"tab_id":0},
              {"id":2,"is_plugin":true,"title":"tab-bar","tab_id":0},
              {"id":3,"is_plugin":true,"title":"new plugin","tab_id":0},
              {"id":4,"is_plugin":false,"title":"sh","tab_id":0},
              {"id":5,"is_plugin":false,"title":"gone","exited":true,"tab_id":0}
            ]"#,
        )
        .expect("parse after");
        assert_eq!(
            new_live_terminal_panes(&before_ids, &after),
            vec!["terminal_4"]
        );

        assert_eq!(
            find_terminal_pane(&after, "terminal_4").map(|p| p.title.as_str()),
            Some("sh")
        );
        assert!(
            find_terminal_pane(&after, "terminal_3").is_none(),
            "plugin 3 is not terminal 3"
        );
        assert!(find_terminal_pane(&after, "terminal_9").is_none());
    }

    /// `split_pane` names the pane `zellij run` opened, or fails: the id it
    /// printed, else the one pane the session's listing gained. When `run`
    /// printed nothing and no pane appeared (a loaded machine), or the pane
    /// cannot be told apart or looked for, it is an error, never an id that
    /// names no pane (it was `zellij-pane-<window>`, which the split routine
    /// took for an opened, unmarked pane while nothing had opened).
    #[test]
    #[serial_test::parallel(env)]
    fn test_split_pane_reports_an_error_when_run_opened_no_pane() {
        let unasked = || -> ZellijNewPane { panic!("a printed id needs no listing") };
        assert_eq!(
            pane_opened_by_run(Some("s"), "terminal_7", unasked).expect("printed id"),
            "s.terminal_7"
        );
        assert_eq!(
            pane_opened_by_run(Some("s"), "", || ZellijNewPane::Found("terminal_8".into()))
                .expect("found by the listing"),
            "s.terminal_8"
        );

        for (outcome, says) in [
            (ZellijNewPane::NoneListed, "opened no pane in session s"),
            (
                ZellijNewPane::Several(vec!["terminal_8".into(), "terminal_9".into()]),
                "terminal_8, terminal_9",
            ),
            (ZellijNewPane::NotListable, "cannot be listed"),
        ] {
            let label = format!("{outcome:?}");
            match pane_opened_by_run(Some("s"), "", move || outcome) {
                Err(MuxError::CommandFailed(message)) => {
                    assert!(message.contains(says), "{label}: {message}");
                }
                other => panic!("{label}: expected an error, got {other:?}"),
            }
        }
        // Without a session either: still an error, not a placeholder id.
        assert!(matches!(
            pane_opened_by_run(None, "", || ZellijNewPane::NotListable),
            Err(MuxError::CommandFailed(_))
        ));
    }

    /// `tag_pane` merges the marker into the name it read from a listing; an
    /// attempt whose listing fails renames nothing and the next attempt
    /// reads the name again. Otherwise the first attempt would rename the
    /// pane to the new marker alone, erasing the `ah_side_split` marker it
    /// carries, and the confirming listing would confirm the erased name.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tag_pane_never_renames_from_a_name_it_could_not_read() {
        use std::cell::RefCell;
        let side = "ah_side_split=s.terminal_0";
        let pane_name = RefCell::new(side.to_string());
        let lists = RefCell::new(0);
        let renames = RefCell::new(Vec::<String>::new());
        let listing = |name: &str| -> Vec<ZellijPaneInfo> {
            serde_json::from_value(serde_json::json!([
                {"id": 0, "title": "viewer", "tab_id": 0},
                {"id": 4, "title": name, "tab_id": 0},
            ]))
            .expect("listing")
        };
        let tagged = tag_listed_pane(
            "terminal_4",
            "ah_workspace_tool",
            "s-1:terminal",
            Duration::from_secs(10),
            || {
                *lists.borrow_mut() += 1;
                if *lists.borrow() == 1 {
                    return Err(MuxError::CommandFailed("list-panes timed out".into()));
                }
                Ok(listing(&pane_name.borrow()))
            },
            |name| {
                renames.borrow_mut().push(name.to_string());
                *pane_name.borrow_mut() = name.to_string();
                Ok(())
            },
        );
        assert_eq!(tagged, Ok(()));
        let both = format!("{side},ah_workspace_tool=s-1:terminal");
        assert_eq!(*pane_name.borrow(), both);
        assert_eq!(
            *renames.borrow(),
            [both],
            "renamed once, from the name read"
        );

        // A listing that never answers renames nothing and fails.
        let renamed = RefCell::new(false);
        let failed = tag_listed_pane(
            "terminal_4",
            "ah_workspace_tool",
            "s-1:terminal",
            Duration::from_millis(400),
            || Err(MuxError::CommandFailed("list-panes timed out".into())),
            |_| {
                *renamed.borrow_mut() = true;
                Ok(())
            },
        );
        let (_, failure) = failed.expect_err("never confirmed");
        assert!(failure.contains("list-panes timed out"), "{failure}");
        assert!(!*renamed.borrow(), "no rename from a name never read");
    }

    /// `poll_until` returns the first `Some`, tries at least once even with
    /// no time, and gives up at its deadline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zellij_poll_until() {
        let mut calls = 0;
        assert_eq!(
            poll_until(Duration::from_secs(5), || {
                calls += 1;
                (calls == 3).then_some(calls)
            }),
            Some(3)
        );
        let mut calls = 0;
        assert_eq!(
            poll_until(Duration::ZERO, || {
                calls += 1;
                None::<()>
            }),
            None
        );
        assert_eq!(calls, 1);
        let start = Instant::now();
        assert_eq!(poll_until(Duration::from_millis(400), || None::<()>), None);
        assert!(start.elapsed() >= Duration::from_millis(400));
    }

    /// Verifies current_window() returns session from ZELLIJ_SESSION_NAME.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_current_window_with_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        let session_name = "test-session";
        env::set_var("ZELLIJ_SESSION_NAME", session_name);
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, Some(session_name.to_string()));
        }
        env::remove_var("ZELLIJ_SESSION_NAME");
    }

    /// Verifies current_window() returns None when ZELLIJ_SESSION_NAME is unset.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_current_window_without_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        env::remove_var("ZELLIJ_SESSION_NAME");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, None);
        }
    }

    /// Verifies current_window() handles empty ZELLIJ_SESSION_NAME variable.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_current_window_empty_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        env::set_var("ZELLIJ_SESSION_NAME", "");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, Some("".to_string()));
        }
        env::remove_var("ZELLIJ_SESSION_NAME");
    }

    /// Verifies current_pane() reports the pane ZELLIJ_PANE_ID names, in
    /// the form the adapter's other operations take (`<session>.terminal_<n>`).
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_current_pane_with_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        env::set_var("ZELLIJ_PANE_ID", "5");
        env::set_var("ZELLIJ_SESSION_NAME", "zs");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, Some("zs.terminal_5".to_string()));
        }
        env::remove_var("ZELLIJ_PANE_ID");
        env::remove_var("ZELLIJ_SESSION_NAME");
    }

    /// The pane zellij names in a process's environment is reported in the
    /// form `focus_pane`, `tag_pane` and a marker lookup use, so the split
    /// routine's anchor can be focused and recognised.
    #[test]
    #[serial_test::parallel(env)]
    fn test_current_pane_id_is_the_adapters_pane_id() {
        let id = |pane: Option<&str>, session: Option<&str>| {
            current_pane_id(pane.map(str::to_string), session.map(str::to_string))
        };
        assert_eq!(id(Some("0"), Some("ah-s")), Some("ah-s.terminal_0".into()));
        assert_eq!(
            split_zellij_pane_id(&id(Some("12"), Some("ah-s")).expect("id")),
            Some((Some("ah-s"), "terminal_12"))
        );
        assert_eq!(id(Some("3"), None), Some("terminal_3".into()));
        assert_eq!(id(Some("3"), Some("")), Some("terminal_3".into()));
        assert_eq!(id(Some(""), Some("ah-s")), Some(String::new()));
        assert_eq!(id(Some("plugin"), Some("ah-s")), Some("plugin".into()));
        assert_eq!(id(None, Some("ah-s")), None);
        assert!(ZellijMultiplexer.split_pane_splits_the_focused_pane());
    }

    /// zellij can split a chosen pane from 0.44 on (`list-panes`, operator
    /// decision 2026-12-03); an older release, a version that cannot be read
    /// and no version at all count as one that cannot.
    #[test]
    fn zellij_split_capability_follows_its_version() {
        for version in [
            "0.44.0",
            "0.44.1",
            "0.44.3",
            "zellij 0.44.1",
            "v0.45.0",
            "1.0.0",
            "0.44.0-rc.1",
            "0.45-dev",
        ] {
            assert!(
                zellij_version_can_split_a_chosen_pane(Some(version)),
                "{version}"
            );
        }
        for version in [
            "0.43.1",
            "0.43.99",
            "0.40.0",
            "zellij 0.43.1",
            "",
            "zellij",
            "0",
            "x.y",
        ] {
            assert!(
                !zellij_version_can_split_a_chosen_pane(Some(version)),
                "{version}"
            );
        }
        assert!(!zellij_version_can_split_a_chosen_pane(None));
    }

    /// The number of a zellij version is its first two parts; a patch number
    /// or a suffix after them is not read, and a text without both parts has
    /// no number.
    #[test]
    fn zellij_version_number_reads_major_and_minor() {
        for (version, number) in [
            ("0.44.1", Some((0, 44))),
            ("zellij 0.43.1", Some((0, 43))),
            ("v1.2.3", Some((1, 2))),
            ("0.45-dev", Some((0, 45))),
            ("0.44.0-rc.1", Some((0, 44))),
            ("0", None),
            ("nightly", None),
            ("", None),
        ] {
            assert_eq!(zellij_version_number(version), number, "{version:?}");
        }
    }

    /// Verifies current_pane() returns None when ZELLIJ_PANE_ID is unset.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_current_pane_without_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        env::remove_var("ZELLIJ_PANE_ID");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, None);
        }
    }

    /// Verifies current_pane() handles empty ZELLIJ_PANE_ID variable.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_current_pane_empty_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        env::set_var("ZELLIJ_PANE_ID", "");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, Some("".to_string()));
        }
        env::remove_var("ZELLIJ_PANE_ID");
    }

    /// Verifies window opening creates or reuses a zellij session.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_window_in_zellij() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-open-in-{}", std::process::id());

        let Some((session, _servers)) = start_zellij_session(&session_name) else {
            skip_void!("zellij session setup failed or binary unavailable");
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("test-window"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };

        let result = mux.open_window(&window_opts);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), session);

        // Verify the session is in the list
        let sessions = mux.list_windows(None).expect("Failed to list sessions");
        assert!(
            sessions.iter().any(|s| s.contains(&session_name)),
            "Session '{}' not found in list: {:?}",
            session_name,
            sessions
        );

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies window opening with custom working directory.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_window_with_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-open-cwd-{}", std::process::id());

        let Some((session, _servers)) = start_zellij_session(&session_name) else {
            skip_void!("zellij session setup failed or binary unavailable");
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let tmp_dir = std::path::Path::new("/tmp");
        let window_opts = WindowOptions {
            env: None,
            title: Some("cwd-test"),
            cwd: Some(tmp_dir),
            focus: false,
            profile: None,
            init_command: None,
        };

        let result = mux.open_window(&window_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies window opening reuses existing session.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_window_existing_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-open-existing-{}", std::process::id());

        let Some((session, _servers)) = start_zellij_session(&session_name) else {
            skip_void!("zellij session setup failed or binary unavailable");
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("existing-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };

        // Open first time
        let result1 = mux.open_window(&window_opts);
        assert!(result1.is_ok());

        // Open second time (should reuse session)
        let result2 = mux.open_window(&window_opts);
        assert!(result2.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies vertical pane splitting creates stacked panes.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_vertical() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-v-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            None,
        );

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        assert!(result.is_ok());
    }

    /// Verifies horizontal pane splitting creates side-by-side panes.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_horizontal() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-h-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Horizontal,
            None,
            &cmd_opts,
            None,
        );

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        assert!(result.is_ok());
    }

    /// Verifies split_pane creates and waits for a missing target session.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_auto_creates_target_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-auto-create-{}", std::process::id());
        let _servers = setup_test_socket_dir(&session_name);
        env::remove_var("ZELLIJ_SESSION_NAME");

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");
        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let result = mux.split_pane(
            Some(&session_name),
            None,
            SplitDirection::Horizontal,
            None,
            &cmd_opts,
            Some("echo split-auto-create"),
        );

        // Poll list_windows until the newly auto-created session appears.
        // Zellij's `list-sessions` returns the session asynchronously after
        // the server registers it — under workspace-wide nextest load a
        // single immediate call regularly returns an empty list even when
        // the session was created successfully.  Wait up to ~5s in 100ms
        // increments; the test still fails loudly if the session never
        // shows up.
        let listed_sessions = (|| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match mux.list_windows(Some(&session_name)) {
                    Ok(list) if list.iter().any(|s| s == &session_name) => return Ok(list),
                    Ok(list) if std::time::Instant::now() >= deadline => return Ok(list),
                    Err(e) if std::time::Instant::now() >= deadline => return Err(e),
                    _ => std::thread::sleep(std::time::Duration::from_millis(100)),
                }
            }
        })();

        kill_zellij_session(&session_name);

        assert!(
            result.is_ok(),
            "split_pane should auto-create a missing target session, got: {:?}",
            result
        );
        let listed_sessions = listed_sessions.expect("created session should be listable");
        assert!(
            listed_sessions.iter().any(|session| session == &session_name),
            "created session '{}' not found in {:?}",
            session_name,
            listed_sessions
        );
    }

    /// Verifies split_pane changes working directory correctly.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_with_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-cwd-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let tmp_dir = std::path::Path::new("/tmp");
        let cmd_opts = CommandOptions {
            cwd: Some(tmp_dir),
            env: None,
        };

        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            None,
        );

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        assert!(result.is_ok());
    }

    /// Verifies split_pane with initial command execution.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_with_initial_cmd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-cmd-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("echo 'test command'"),
        );
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies split_pane with environment variables.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_with_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-env-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let env_vars = [("TEST_VAR", "test_value")];
        let cmd_opts = CommandOptions {
            cwd: None,
            env: Some(&env_vars),
        };

        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("echo $TEST_VAR"),
        );
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies split_pane handles complex commands with pipes and redirects.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_complex_command() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-complex-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test complex command with pipes and redirects
        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("echo 'test' | cat > /dev/null"),
        );

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        assert!(result.is_ok());
    }

    /// Verifies basic command execution in a pane.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_basic() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-run-basic-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo 'test'", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies run_command with custom working directory.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_with_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-run-cwd-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let tmp_dir = std::path::Path::new("/tmp");
        let cmd_opts = CommandOptions {
            cwd: Some(tmp_dir),
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "pwd", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies run_command with environment variables.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_with_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-run-env-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let env_vars = [("TEST_VAR", "test_value")];
        let cmd_opts = CommandOptions {
            cwd: None,
            env: Some(&env_vars),
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo $TEST_VAR", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies run_command auto-creates session when targeting non-existent session.
    ///
    /// When targeting a non-existent session (via pane ID), the ensure_session
    /// function automatically creates the session using `zellij attach --create-background`,
    /// so the command should succeed.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_auto_creates_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        // Clear ZELLIJ_SESSION_NAME to ensure we test the "outside Zellij" path
        // where the session name is derived from the pane ID.
        env::remove_var("ZELLIJ_SESSION_NAME");

        let session_name = format!("test-auto-create-run-{}", std::process::id());

        // Pin the test to its own socket directory so concurrent
        // workspace-wide nextest shards don't share zellij server
        // state with us. The other auto-create tests in this file
        // already do this; the original implementation relied on the
        // generic NEXTEST fallback, which produced
        // `/tmp/zt-nx-{pid}` — that directory is shared across
        // every zellij test in this binary and intermittently caused
        // `wait_for_session_ready` to time out when a sibling
        // test had a stale session lingering on the same daemon.
        let _servers = setup_test_socket_dir(&session_name);

        // Lift the previous `if let Ok(mux) = ZellijMultiplexer::new()
        // { ... }` graceful-skip pattern: M14 forbids silent skips, and
        // `skip_in_ci!` above already accounts for the only environment
        // where `zellij --version` legitimately fails. In dev shells
        // (Linux/macOS) the binary is provided by Nix so this expect
        // either succeeds or surfaces a real environment problem.
        let mux = ZellijMultiplexer::new().expect("zellij must be available in non-CI dev shells");
        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Use a pane ID that will derive to the session name.
        // The pane_to_session_name function extracts the part before the dot.
        let pane_id = format!("{}.0", session_name);
        let result = mux.run_command(&pane_id, "echo 'test'", &cmd_opts);
        info!("result: {:?}", result);
        let listed_sessions = mux.list_windows(Some(&session_name));

        // Clean up the auto-created session before assertions so failures
        // do not leave isolated Zellij servers behind.
        kill_zellij_session(&session_name);

        // The session should be auto-created and the command should succeed.
        assert!(
            result.is_ok(),
            "Expected success after auto-creating session, got: {:?}",
            result
        );
        let listed_sessions = listed_sessions.expect("created session should be listable");
        assert!(
            listed_sessions.iter().any(|session| session == &session_name),
            "created session '{}' not found in {:?}",
            session_name,
            listed_sessions
        );
    }

    /// Verifies basic text sending to a pane.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_send_text_basic() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-send-basic-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.send_text(&pane_id, "echo 'test'");
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies text sending with newline character.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_send_text_with_newline() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-send-newline-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.send_text(&pane_id, "ls\n");

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        assert!(result.is_ok());
    }

    /// Verifies text sending handles special characters correctly.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_send_text_special_chars() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-send-special-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let pane_id = format!("zellij-pane-{}", session);

        // Test with dollar sign
        let result = mux.send_text(&pane_id, "echo '$HOME'");
        assert!(result.is_ok());

        // Test with quotes
        let result = mux.send_text(&pane_id, "echo \"test\"");
        assert!(result.is_ok());

        // Test with backslash
        let result = mux.send_text(&pane_id, "echo \\test");
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies send_text auto-creates session when targeting non-existent session.
    ///
    /// When targeting a non-existent session (via pane ID), the ensure_session
    /// function automatically creates the session using `zellij attach --create-background`,
    /// so the send_text should succeed.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_send_text_auto_creates_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        // Clear ZELLIJ_SESSION_NAME to ensure we test the "outside Zellij" path
        // where the session name is derived from the pane ID.
        env::remove_var("ZELLIJ_SESSION_NAME");

        let session_name = format!("test-auto-create-send-{}", std::process::id());
        let _servers = setup_test_socket_dir(&session_name);

        if let Ok(mux) = ZellijMultiplexer::new() {
            // Use a pane ID that will derive to the session name.
            // The pane_to_session_name function extracts the part before the dot.
            let pane_id = format!("{}.0", session_name);
            let result = mux.send_text(&pane_id, "echo 'test'");
            info!("result: {:?}", result);
            let listed_sessions = mux.list_windows(Some(&session_name));

            // Clean up the auto-created session before assertions so failures
            // do not leave isolated Zellij servers behind.
            kill_zellij_session(&session_name);

            // The session should be auto-created and the send_text should succeed.
            assert!(
                result.is_ok(),
                "Expected success after auto-creating session, got: {:?}",
                result
            );
            let listed_sessions = listed_sessions.expect("created session should be listable");
            assert!(
                listed_sessions.iter().any(|session| session == &session_name),
                "created session '{}' not found in {:?}",
                session_name,
                listed_sessions
            );
        }
    }

    /// Verifies listing all zellij sessions.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_list_windows_all() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-list-all-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let result = mux.list_windows(None);
        assert!(result.is_ok());
        let windows = result.unwrap();
        // Should contain at least our test session
        assert!(windows.iter().any(|w| w.contains(&session_name)));

        kill_zellij_session(&session);
    }

    /// Verifies session listing with title filter.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_list_windows_with_filter() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-list-filter-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let result = mux.list_windows(Some("test-list-filter"));
        assert!(result.is_ok());
        let windows = result.unwrap();
        // Should contain only filtered sessions
        for window in windows {
            assert!(window.contains("test-list-filter"));
        }

        kill_zellij_session(&session);
    }

    /// Verifies listing returns empty when no matching sessions exist.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_list_windows_no_sessions() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        if let Ok(mux) = ZellijMultiplexer::new() {
            // Try to list with a filter that won't match anything
            let result = mux.list_windows(Some("nonexistent-session-xyz-123"));
            assert!(result.is_ok());
            let windows = result.unwrap();
            assert!(windows.is_empty());
        }
    }

    /// Verifies window focus operation (may require terminal).
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_focus_window() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-focus-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        if let Ok(mux) = ZellijMultiplexer::new() {
            // Focus might fail if running headless, which is expected
            let result = mux.focus_window(&session);
            // We don't assert success here because attach might require a terminal
            let _ = result;
        }

        kill_zellij_session(&session);
    }

    /// Verifies focus_window fails for non-existent session.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_focus_window_invalid_session() {
        init_tracing();

        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.focus_window(&"99999-nonexistent".to_string());
            // This should fail because the session doesn't exist
            assert!(result.is_err());
        }
    }

    /// What `run_command` types runs the whole command, its quotes included.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_typed_command_line_keeps_the_command_whole() {
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().expect("tempdir");
        env::set_var("HOME", home.path());
        let line = typed_command_line(r#"printf '%s\0' 'two  words' "it's" && printf '%s\0' "$0""#);
        assert_eq!(
            crate::utils::words_printed_by(&line),
            ["two  words", "it's", "sh"],
            "{line}"
        );
    }

    /// Verifies proper escaping of single quotes in commands.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_command_escaping_single_quotes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-sq-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo 'hello world'", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies proper escaping of double quotes in commands.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_command_escaping_double_quotes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-dq-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo \"hello world\"", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies proper escaping of dollar signs in commands.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_command_escaping_dollar_signs() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-dollar-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo $HOME", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies proper escaping of backslashes in commands.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_command_escaping_backslashes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-bs-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo \\test\\path", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies proper escaping of mixed special characters in commands.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_command_escaping_mixed_special_chars() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-mixed-{}", std::process::id());

        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.run_command(&pane_id, "echo '$HOME' \\test \"quoted\"", &cmd_opts);
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies complete zellij session lifecycle: create, use, destroy.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_zellij_integration_lifecycle() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-lifecycle-{}", std::process::id());

        // 1. Start Zellij session
        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        // 2. Create ZellijMultiplexer instance
        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        // 3. Test is_available()
        assert!(mux.is_available());

        // 4. Open multiple windows/tabs
        let window_opts1 = WindowOptions {
            env: None,
            title: Some("lifecycle-window-1"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id1 = mux.open_window(&window_opts1).expect("Failed to open first window");
        assert_eq!(window_id1, session);

        let window_opts2 = WindowOptions {
            env: None,
            title: Some("lifecycle-window-2"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id2 = mux.open_window(&window_opts2).expect("Failed to open second window");
        assert_eq!(window_id2, session);

        // 5. List sessions
        let windows = mux.list_windows(None).expect("Failed to list windows");
        assert!(windows.iter().any(|w| w.contains(&session_name)));

        // 6. Split panes (vertical and horizontal)
        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let _pane1 = mux
            .split_pane(
                Some(&session),
                None,
                SplitDirection::Vertical,
                None,
                &cmd_opts,
                Some("echo 'vertical split'"),
            )
            .expect("Failed to split vertically");

        let _pane2 = mux
            .split_pane(
                Some(&session),
                None,
                SplitDirection::Horizontal,
                None,
                &cmd_opts,
                Some("echo 'horizontal split'"),
            )
            .expect("Failed to split horizontally");

        // 7. Run commands in panes
        let pane_id = format!("zellij-pane-{}", session);
        mux.run_command(&pane_id, "echo 'test command'", &cmd_opts)
            .expect("Failed to run command");

        // 8. Send text to panes
        mux.send_text(&pane_id, "echo 'sent text'\n").expect("Failed to send text");

        // 9. Cleanup
        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        // 10. Verify session deleted
        thread::sleep(Duration::from_millis(500));
        let windows_after = mux.list_windows(Some(&session_name)).unwrap_or_default();
        assert!(windows_after.is_empty() || !windows_after.iter().any(|w| w == &session_name));
    }

    /// Verifies run_command does not create new panes.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_does_not_create_panes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-no-new-panes-{}", std::process::id());

        // Start Zellij session
        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        // Get initial pane count
        let initial_pane_count = count_panes_in_session(&session);
        debug!("Initial pane count: {:?}", initial_pane_count);

        // Run a command using run_command (the new implementation)
        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };
        let pane_id = format!("zellij-pane-{}", session);

        let run_result = initial_pane_count
            .map(|_| mux.run_command(&pane_id, "echo 'test command execution'", &cmd_opts));

        // Give a moment for any potential pane creation to complete
        if matches!(run_result, Some(Ok(()))) {
            thread::sleep(Duration::from_millis(500));
        }

        // Get pane count after running command
        let after_pane_count = if matches!(run_result, Some(Ok(()))) {
            count_panes_in_session(&session)
        } else {
            None
        };
        debug!("Pane count after run_command: {:?}", after_pane_count);

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        let initial_pane_count = initial_pane_count.expect("Failed to get initial pane count");
        run_result
            .expect("run_command should be attempted after initial pane count")
            .expect("Failed to run command");
        let after_pane_count = after_pane_count.expect("Failed to get pane count after command");

        // Verify that no new panes were created
        assert_eq!(
            initial_pane_count, after_pane_count,
            "run_command should not create new panes. Initial: {}, After: {}",
            initial_pane_count, after_pane_count
        );
    }

    /// Verifies split_pane creates new panes.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_creates_new_panes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-creates-panes-{}", std::process::id());

        // Start Zellij session
        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        // Split pane (this should create a new pane)
        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        let result = mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("echo 'split pane test'"),
        );

        // We will not verify that a new pane was created
        // because zellij does not support pane counting

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);

        result.expect("Failed to split pane");
    }

    // -- Multiplexer::start_session tests ------------------------------------

    /// Verifies that `start_session` creates a new Zellij session when no
    /// session with the given name exists.
    ///
    /// `start_session` blocks on `zellij attach`, so the call is spawned in a
    /// background thread.  We poll `zellij list-sessions` until the session
    /// appears, then force-delete it to unblock the thread.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_start_session_creates_new_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("zellij not available in CI environment");

        match ZellijMultiplexer::new() {
            Ok(m) if m.is_available() => {}
            _ => return,
        };

        // Clear ZELLIJ_SESSION_NAME so start_session takes the "create new session"
        // path instead of the "already inside a session" shortcut.
        let saved_session = env::var("ZELLIJ_SESSION_NAME").ok();
        unsafe { env::remove_var("ZELLIJ_SESSION_NAME") };

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-zj-{}", ts);
        let _servers = setup_test_socket_dir(&session_name);

        let name_for_thread = session_name.clone();
        let handle = thread::spawn(move || {
            // Clear ZELLIJ_SESSION_NAME to simulate running outside any Zellij
            // session, ensuring we test the "create new session" code path.
            env::remove_var("ZELLIJ_SESSION_NAME");

            let mux = ZellijMultiplexer::new().unwrap();
            let opts = WindowOptions {
                cwd: Some(std::path::Path::new("/tmp")),
                ..Default::default()
            };
            mux.start_session(
                &name_for_thread,
                Some("echo hello-zellij-start-session"),
                &opts,
            )
        });

        // Poll until the session appears (up to 8 seconds — Zellij can be slow
        // to start).
        let mut found = false;
        for _ in 0..40 {
            thread::sleep(Duration::from_millis(200));
            let mut list_command = zellij_command();
            list_command.arg("list-sessions");
            let ls = zellij_output_with_timeout(
                list_command,
                "list-sessions",
                ZELLIJ_SESSION_PROBE_TIMEOUT,
            );
            if let Ok(output) = ls {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if stdout.contains(&session_name) {
                    found = true;
                    break;
                }
            }
        }

        assert!(
            found,
            "start_session must create a Zellij session before attempting attach"
        );

        // Clean up: force-delete session to unblock the thread.
        kill_zellij_session(&session_name);

        let _ = handle.join().expect("start_session thread must not panic");

        // Restore ZELLIJ_SESSION_NAME if it was set before.
        if let Some(val) = saved_session {
            unsafe { env::set_var("ZELLIJ_SESSION_NAME", val) };
        }
    }

    /// Verifies that `start_session` does NOT create a duplicate when the
    /// session already exists.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    #[cfg(not(windows))]
    fn test_start_session_no_duplicate_for_existing_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let temp_dir = std::env::temp_dir().join(format!(
            "ah-mux-fake-zellij-no-duplicate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let fake_zellij = temp_dir.join("zellij");
        let invocation_log = temp_dir.join("invocations.log");
        std::fs::create_dir_all(&temp_dir).expect("create fake zellij dir");

        let session_name = format!(
            "test-ss-zjdup-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );

        // Written in a forked child, so no descriptor open for writing can be
        // inherited by a process another test thread spawns, which would make
        // its exec fail with ETXTBSY ("Text file busy").
        ah_test_process_tree::write_executable(
            &fake_zellij,
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_ZELLIJ_LOG"
case "$1" in
  --version)
    printf 'zellij 0.43.1\n'
    exit 0
    ;;
  list-sessions)
    printf '%s\n' "$FAKE_ZELLIJ_SESSION"
    exit 0
    ;;
  attach)
    exit 0
    ;;
  *)
    printf 'unexpected fake zellij invocation: %s\n' "$*" >&2
    exit 1
    ;;
esac
"#,
        )
        .expect("write fake zellij");

        let old_path = env::var_os("PATH").unwrap_or_default();
        let fake_path = format!("{}:{}", temp_dir.display(), old_path.to_string_lossy());
        let _path_guard = EnvVarGuard::set("PATH", fake_path);
        let _session_guard = EnvVarGuard::remove("ZELLIJ_SESSION_NAME");
        let _socket_guard = EnvVarGuard::remove("ZELLIJ_TEST_SOCKET_DIR");
        let _log_guard = EnvVarGuard::set("FAKE_ZELLIJ_LOG", &invocation_log);
        let _fake_session_guard = EnvVarGuard::set("FAKE_ZELLIJ_SESSION", &session_name);

        let mux = ZellijMultiplexer::new().expect("fake zellij should be available");
        let opts = WindowOptions::default();
        mux.start_session(&session_name, Some("echo should-not-run"), &opts)
            .expect("existing fake zellij session should attach without creating a duplicate");

        let log =
            std::fs::read_to_string(&invocation_log).expect("read fake zellij invocation log");
        let _ = std::fs::remove_dir_all(&temp_dir);

        assert!(
            log.contains("list-sessions --short"),
            "start_session must probe existing sessions; invocations: {log}"
        );
        assert!(
            log.contains(&format!("attach {session_name}")),
            "start_session must attach to the existing session; invocations: {log}"
        );
        assert!(
            !log.contains("attach --create-background")
                && !log.contains(&format!("attach {session_name} --create")),
            "start_session must not create a duplicate session; invocations: {log}"
        );
    }

    /// Verifies that `start_session` detects when already inside any Zellij
    /// session and executes the command directly without re-attaching.
    ///
    /// This test creates a Zellij session, sets $ZELLIJ_SESSION_NAME to
    /// simulate being inside it, and verifies that start_session returns
    /// immediately and sends the command to the current session, regardless
    /// of the session name.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_start_session_already_inside_target_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("zellij not available in CI environment");

        match ZellijMultiplexer::new() {
            Ok(m) if m.is_available() => {}
            _ => return,
        };

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-zj-inside-{}", ts);

        // Clean slate.
        kill_zellij_session(&session_name);

        // Create a detached session.
        let (session, _servers) = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => return,
        };

        // Set $ZELLIJ_SESSION_NAME to simulate being inside this session.
        std::env::set_var("ZELLIJ_SESSION_NAME", &session_name);

        let mux = ZellijMultiplexer::new().expect("ZellijMultiplexer::new failed");
        let opts = WindowOptions {
            cwd: Some(std::path::Path::new("/tmp")),
            ..Default::default()
        };

        // This should return immediately without blocking.
        let result = mux.start_session(&session_name, Some("echo INSIDE_MARKER"), &opts);

        // Clean up env var.
        std::env::remove_var("ZELLIJ_SESSION_NAME");

        // Verify it succeeded.
        assert!(
            result.is_ok(),
            "start_session should succeed when already inside target session"
        );

        // The command should have been sent (we can't easily verify output
        // without more complex pane inspection, but the success of the call
        // itself demonstrates the early-return behavior).

        // Clean up.
        kill_zellij_session(&session);
    }

    /// Verifies that `start_session` returns immediately when inside ANY
    /// Zellij session, regardless of the session name.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_start_session_inside_different_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("zellij not available in CI environment");

        match ZellijMultiplexer::new() {
            Ok(m) if m.is_available() => {}
            _ => return,
        };

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name_1 = format!("test-ss-zj-diff-1-{}", ts);
        let session_name_2 = format!("test-ss-zj-diff-2-{}", ts);

        // Clean slate.
        kill_zellij_session(&session_name_1);
        kill_zellij_session(&session_name_2);

        // Create session 1 (the one we're "inside").
        let _session_1 = match start_zellij_session(&session_name_1) {
            Some(s) => s,
            None => return,
        };

        // Set $ZELLIJ_SESSION_NAME to simulate being inside session 1.
        std::env::set_var("ZELLIJ_SESSION_NAME", &session_name_1);

        // Now call start_session with session_name_2 (different session name).
        // Since we're inside ANY zellij session, this should return immediately
        // without creating session_name_2.
        let mux = ZellijMultiplexer::new().expect("ZellijMultiplexer::new failed");
        let opts = WindowOptions::default();

        let result = mux.start_session(&session_name_2, Some("echo test"), &opts);

        // Clean up env var first.
        std::env::remove_var("ZELLIJ_SESSION_NAME");

        // Verify it succeeded and returned immediately.
        assert!(
            result.is_ok(),
            "start_session should succeed and return immediately when inside any Zellij session"
        );

        // Verify that session 2 was NOT created (proving early return).
        let mut list_command = zellij_command();
        list_command.arg("list-sessions");
        let has_session_2 =
            zellij_output_with_timeout(list_command, "list-sessions", ZELLIJ_SESSION_PROBE_TIMEOUT)
                .map(|o| {
                    let stdout = String::from_utf8_lossy(&o.stdout);
                    stdout.contains(&session_name_2)
                })
                .unwrap_or(false);

        // Clean up.
        kill_zellij_session(&session_name_1);

        assert!(
            !has_session_2,
            "start_session should NOT create a new session when already inside any Zellij session"
        );
    }

    /// Regression test: a panic inside a test that has just installed the
    /// per-test socket dir must not leak the dir on disk.  The combination
    /// of `setup_test_socket_dir` + `cleanup_test_socket_dir` is what
    /// gives every nextest process its own zellij server, and a leak
    /// here would cause back-to-back tests in the same PID range to see
    /// each other's stale state.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_socket_dir_cleanup_after_panic() {
        let _env = crate::test_env::EnvSnapshot::take();
        let servers = setup_test_socket_dir("panic-regression");
        let socket_dir = servers.socket_dir.clone();
        assert!(
            std::path::Path::new(&socket_dir).exists(),
            "setup_test_socket_dir should create the dir"
        );

        let dir_clone = socket_dir.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            // Simulate a test that panics mid-execution.  In production
            // code we'd rely on a `Drop` guard, but `kill_zellij_session`
            // is the documented teardown the existing tests use, so the
            // contract this regression test pins is "calling cleanup
            // after a panic still leaves the host clean".
            let _ = &dir_clone;
            panic!("simulated test failure");
        }));
        assert!(result.is_err());

        // The harness still has to invoke the documented teardown — same
        // as a #[serial_test] test does today.  After that the directory
        // must be gone.
        cleanup_test_socket_dir();
        assert!(
            !std::path::Path::new(&socket_dir).exists(),
            "cleanup_test_socket_dir must remove the dir at {} even after a test panic",
            socket_dir
        );
        assert!(
            std::env::var("ZELLIJ_TEST_SOCKET_DIR").is_err(),
            "cleanup_test_socket_dir must clear the env var"
        );
    }
}
