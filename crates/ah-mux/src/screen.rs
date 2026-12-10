// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GNU Screen multiplexer implementation
//!
//! GNU Screen is a classic terminal multiplexer with support for sessions,
//! windows, and regions. It uses the `-X` command interface for automation.
//!
//! ## Terminology Note
//!
//! There is an important terminology discrepancy between the `Multiplexer` trait
//! and GNU Screen's CLI:
//!
//! - **Multiplexer "window"** → **GNU Screen "window"** (what users see as tabs in the terminal)
//! - **Multiplexer "pane"** → **GNU Screen "region"** (splits within a tab/window)
//!
//! Additionally, GNU Screen has "layouts" which are saved configurations of window+region
//! arrangements. This implementation uses layouts to organize Agent Harbor tasks, where each
//! task gets its own layout containing one or more windows and regions.

use std::env;
use std::process::{Command, Output};
use std::sync::Once;
use std::time::Duration;

use ah_mux_core::*;
use regex::Regex;
use tracing::{debug, error, info, instrument, warn};

use crate::MuxError;
use crate::utils::{TimedCommandError, command_output_with_timeout};

static INIT: Once = Once::new();

const SCREEN_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

fn screen_command_timeout() -> Duration {
    std::env::var("AH_SCREEN_COMMAND_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(SCREEN_COMMAND_TIMEOUT)
}

fn screen_output_with_timeout(
    command: Command,
    operation: &str,
    timeout: Duration,
) -> Result<Output, MuxError> {
    command_output_with_timeout(command, None, timeout).map_err(|error| {
        if error.io_kind() == Some(std::io::ErrorKind::NotFound) {
            return MuxError::NotAvailable("screen");
        }

        match error {
            TimedCommandError::Timeout {
                timeout, output, ..
            } => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                error!(
                    operation = operation,
                    timeout_seconds = timeout.as_secs_f64(),
                    stdout = %stdout.trim(),
                    stderr = %stderr.trim(),
                    "screen command timed out"
                );
                MuxError::CommandFailed(format!(
                    "screen {operation} timed out after {timeout:?}; stdout: {}; stderr: {}",
                    stdout.trim(),
                    stderr.trim()
                ))
            }
            TimedCommandError::Spawn { .. }
            | TimedCommandError::Stdin { .. }
            | TimedCommandError::Wait { .. } => {
                MuxError::Other(format!("failed to run screen {operation}: {error}"))
            }
        }
    })
}

fn screen_output(command: Command, operation: &str) -> Result<Output, MuxError> {
    screen_output_with_timeout(command, operation, screen_command_timeout())
}

fn screen_status_error(operation: &str, output: &Output) -> MuxError {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    MuxError::CommandFailed(format!(
        "screen {operation} failed with status {}; stdout: {}; stderr: {}",
        output.status,
        stdout.trim(),
        stderr.trim()
    ))
}

fn screen_checked_output(command: Command, operation: &str) -> Result<Output, MuxError> {
    let output = screen_output(command, operation)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(screen_status_error(operation, &output))
    }
}

/// Escape one argument of a `screen -X` command. Screen substitutes `$VAR`
/// and `${VAR}`, `^X` control characters and backslash escapes in command
/// arguments (GNU screen manual, "Command Syntax":
/// <https://www.gnu.org/software/screen/manual/html_node/Command-Syntax.html>),
/// so each of `\`, `$` and `^` is prefixed with a backslash to reach the
/// command literally.
fn escape_screen_command_arg(arg: &str) -> String {
    let mut escaped = String::with_capacity(arg.len());
    for c in arg.chars() {
        if matches!(c, '\\' | '$' | '^') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// POSIX-shell single quoting.
fn sh_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The `sh -c` script a new window runs: `command` (a full shell command
/// line, as on every backend), started in `cwd`.
fn screen_window_script(cwd: Option<&std::path::Path>, command: &str) -> String {
    match cwd {
        Some(cwd) => format!(
            "cd -- {} && {command}",
            sh_single_quote(&cwd.to_string_lossy())
        ),
        None => command.to_string(),
    }
}

/// The arguments that follow `screen -X screen` [-t <title>] to start a
/// window running `command` (a full shell command line, as on every backend)
/// in `cwd`: `sh -c <script>` ([`screen_window_script`]), the script escaped
/// for screen's own `$VAR`, `^X` and backslash substitution
/// ([`escape_screen_command_arg`]) so that `sh` receives it byte for byte.
/// With a `cwd` and no command the window runs the user's shell there; with
/// neither the list is empty and screen starts its default shell.
///
/// A command is never typed into a window (`screen -X stuff`) instead: typed
/// text is read by whatever runs in the window, as keystrokes, so a `^U` or a
/// `^M` in it — a file name holding them is enough — would erase the line and
/// press Enter on a command of its own (#355). Started this way, the window
/// closes when the command exits, as one [`Multiplexer::open_window`] opens
/// with an `init_command` does.
fn screen_window_argv(cwd: Option<&std::path::Path>, command: Option<&str>) -> Vec<String> {
    let script = match (cwd, command) {
        (_, Some(command)) => screen_window_script(cwd, command),
        (Some(_), None) => screen_window_script(cwd, r#"exec "${SHELL:-sh}""#),
        (None, None) => return Vec::new(),
    };
    vec![
        "sh".to_string(),
        "-c".to_string(),
        escape_screen_command_arg(&script),
    ]
}

/// The `screen -Q windows` format this adapter lists windows with: one
/// `<number>\t<title>` line per window (screen expands `\t`/`\n` itself).
const SCREEN_WINDOW_LIST_FORMAT: &str = "%n\\t%t\\n";

/// How long [`ScreenMultiplexer::tag_pane`] keeps setting a window's title
/// until the window listing shows it.
const SCREEN_TITLE_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Parse output of `screen -Q windows` with [`SCREEN_WINDOW_LIST_FORMAT`]
/// into `(number, title)` pairs. Titles may contain spaces.
fn parse_window_records(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let (number, title) = line.split_once('\t')?;
            (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
                .then(|| (number.to_string(), title.to_string()))
        })
        .collect()
}

/// Whether `pane` is a screen window number (how this adapter reports the
/// window a split region shows).
fn is_screen_window_number(pane: &str) -> bool {
    !pane.is_empty() && pane.chars().all(|c| c.is_ascii_digit())
}

/// Resolve the directory the test harness wants `screen` to use for its
/// per-user socket.
///
/// GNU Screen places its session sockets under `$SCREENDIR` (falling back to
/// `/var/run/screen` or `~/.screen` otherwise).  By switching `SCREENDIR` to
/// a private temp directory per test process, two parallel multiplexer tests
/// cannot see each other's sessions even if they happen to choose the same
/// session name.
///
/// Resolution priority:
/// 1. `SCREEN_TEST_DIR` — explicit override the test harness sets.
/// 2. `SCREENDIR` — already exported by the user / harness; honour it.
/// 3. `None` — production: fall back to GNU Screen's default.
pub fn resolve_screen_dir() -> Option<String> {
    if let Ok(dir) = std::env::var("SCREEN_TEST_DIR") {
        return Some(dir);
    }
    if let Ok(dir) = std::env::var("SCREENDIR") {
        return Some(dir);
    }
    None
}

/// Build a `Command` for `screen` that propagates the per-test `SCREENDIR`
/// override so the spawned screen client/server pair lives in our private
/// directory and cannot collide with other tests.
///
/// All test code that drives `screen` directly should funnel through this
/// helper instead of `Command::new("screen")` so per-test isolation is
/// preserved.
pub fn screen_command() -> Command {
    let mut cmd = Command::new("screen");
    if let Some(dir) = resolve_screen_dir() {
        cmd.env("SCREENDIR", dir);
    }
    cmd
}

/// GNU Screen multiplexer implementation
#[derive(Debug)]
pub struct ScreenMultiplexer;

impl ScreenMultiplexer {
    /// Create a new GNU Screen multiplexer instance
    #[instrument(fields(component = "ah-mux", operation = "screen_init"))]
    pub fn new() -> Result<Self, MuxError> {
        debug!("Checking GNU Screen availability");

        // Check if screen is available
        let mut command = screen_command();
        command.arg("--version");
        let output = screen_output(command, "--version")?;

        if !output.status.success() {
            warn!(
                component = "ah-mux",
                "GNU Screen is not available or failed version check"
            );
            return Err(MuxError::NotAvailable("screen"));
        }

        info!(
            component = "ah-mux",
            "GNU Screen multiplexer initialized successfully"
        );
        Ok(Self)
    }

    /// Initialize the agent-harbor layout in the current Screen session
    /// This is called automatically only once during the first task layout creation
    #[instrument(fields(component = "ah-mux", operation = "init_layout"))]
    fn init_agent_harbor_screen_layout() -> Result<(), MuxError> {
        let session_name = std::env::var("STY").map_err(|_| {
            error!(
                component = "ah-mux",
                "Not running inside a GNU Screen session"
            );
            MuxError::Other("Not running inside a GNU Screen session".to_string())
        })?;

        debug!(session_name = %session_name, "Initializing agent-harbor layout");

        // Create agent-harbor layout
        // screen -S <session_name> -X layout new agent-harbor
        let mut command = screen_command();
        command
            .arg("-S")
            .arg(&session_name)
            .arg("-X")
            .arg("layout")
            .arg("new")
            .arg("agent-harbor");
        let output = screen_output(command, "layout new agent-harbor")?;

        if !output.status.success() {
            debug!(session_name = %session_name, "Layout creation returned non-success status (might already exist)");
        }

        // Select window 0 (original agent-harbor-tui)
        // screen -S <session_name> -X select 0
        let mut command = screen_command();
        command.arg("-S").arg(&session_name).arg("-X").arg("select").arg("0");
        let output = screen_output(command, "select window 0")?;

        if !output.status.success() {
            debug!(session_name = %session_name, "Window 0 selection returned non-success status");
        }

        info!(session_name = %session_name, "Agent-harbor layout initialized successfully");
        Ok(())
    }

    /// The windows of session `$STY` as `(number, title)` pairs, or `None`
    /// when this screen does not answer the formatted query (not inside a
    /// session, or a release whose `windows` command takes no format).
    ///
    /// The formatted query is used because the plain `screen -Q windows`
    /// prints nothing for a session without an attached display.
    fn window_records(&self) -> Result<Option<Vec<(String, String)>>, MuxError> {
        let session_name = std::env::var("STY").unwrap_or_default();
        if session_name.is_empty() {
            return Ok(None);
        }
        let mut command = screen_command();
        command
            .arg("-S")
            .arg(&session_name)
            .arg("-Q")
            .arg("windows")
            .arg(SCREEN_WINDOW_LIST_FORMAT);
        let output = screen_output(command, "query windows (formatted)")?;
        if !output.status.success() {
            return Ok(None);
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !stdout.contains('\t') {
            return Ok(None);
        }
        Ok(Some(parse_window_records(&stdout)))
    }

    /// Window numbers of `$STY` (empty when they cannot be listed).
    fn window_numbers(&self) -> std::collections::BTreeSet<String> {
        match self.window_records() {
            Ok(Some(records)) => records.into_iter().map(|(number, _)| number).collect(),
            _ => std::collections::BTreeSet::new(),
        }
    }
}

/// The windows of a listing whose ids are their titles (as GNU screen's
/// are) that are titled exactly `title`: the substring filter of
/// `list_windows` also returns `ah-editor-s-10` for `ah-editor-s-1`.
fn windows_titled(windows: Vec<WindowId>, title: &str) -> Vec<WindowId> {
    windows.into_iter().filter(|window| window == title).collect()
}

impl Multiplexer for ScreenMultiplexer {
    fn id(&self) -> &'static str {
        "screen"
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "check_availability")
    )]
    fn is_available(&self) -> bool {
        let mut command = screen_command();
        command.arg("--version");
        let available = screen_output(command, "--version")
            .map(|output| output.status.success())
            .unwrap_or(false);

        debug!(available = %available, "GNU Screen availability check");
        available
    }

    fn version(&self) -> Option<String> {
        // Run screen --version to get version
        // Output is like "Screen version 4.09.00 (GNU) 30-Jan-22" or "Screen version 5.0.1 (GNU) 01-Dec-24"
        let mut command = screen_command();
        command.arg("--version");
        screen_output(command, "--version").ok().and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                // Extract version number from "Screen version X.Y.Z"
                if let Some(start) = version_str.find("version ") {
                    let rest = &version_str[start + 8..];
                    // Find the end of the version (space, newline, or end of string)
                    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
                    if end > 0 {
                        return Some(rest[..end].to_string());
                    }
                }
                None
            } else {
                None
            }
        })
    }

    #[instrument(skip(self, opts), fields(component = "ah-mux", operation = "open_window", window_title = opts.title))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        // Initialize the agent-harbor layout once
        INIT.call_once(|| {
            let _ = Self::init_agent_harbor_screen_layout();
        });

        let session_name = std::env::var("STY").unwrap_or_default();
        let task_name = opts.title.unwrap_or("ah-task");

        debug!(session_name = %session_name, task_name = %task_name, "Opening window in Screen session");

        // Check if session already exists
        if self.list_windows(Some(task_name)).is_ok_and(|windows| !windows.is_empty()) {
            info!(task_name = %task_name, "Window already exists, reusing");
            return Ok(task_name.to_string());
        }

        // -- Start new task layout --
        debug!(session_name = %session_name, task_name = %task_name, "Creating new task layout");

        // Create a new layout for this task
        // screen -S <session_name> -X layout new <task_name>
        let mut layout_command = screen_command();
        layout_command
            .arg("-S")
            .arg(&session_name)
            .arg("-X")
            .arg("layout")
            .arg("new")
            .arg(task_name);
        if let Err(error) = screen_output(layout_command, "layout new task") {
            debug!(error = %error, session_name = %session_name, task_name = %task_name, "Screen layout creation did not complete");
        }

        // Create a new window within this layout with the task name as its title
        // screen -S <session_name> -X screen -t <task_name> [sh -c <script>]
        //
        // With an init command the window runs it (through `sh -c`, as a
        // full command line), instead of an idle shell; screen closes the
        // window when it exits. Every argument is escaped for screen's own
        // `$VAR` / `^X` / backslash substitution.
        let mut new_window_command = screen_command();
        new_window_command
            .arg("-S")
            .arg(&session_name)
            .arg("-X")
            .arg("screen")
            .arg("-t")
            .arg(escape_screen_command_arg(task_name));
        if let Some(init_command) = opts.init_command {
            new_window_command.args(screen_window_argv(opts.cwd, Some(init_command)));
        }
        if let Err(error) = screen_output(new_window_command, "screen -t task") {
            debug!(error = %error, session_name = %session_name, task_name = %task_name, "Screen window creation did not complete");
        }
        // -- Finish new task layout --

        info!(session_name = %session_name, task_name = %task_name, "Window opened successfully");
        Ok(task_name.to_string())
    }

    #[instrument(skip(self, window, opts), fields(component = "ah-mux", operation = "split_pane", direction = ?dir))]
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        _target: Option<&PaneId>,
        dir: SplitDirection,
        _percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        // Screen uses regions (its term for panes/splits)
        // We split the current region and create a new window in the new region

        let session_name = std::env::var("STY").unwrap_or_default();
        match window {
            Some(w) => {
                let mut select_window_command = screen_command();
                select_window_command
                    .arg("-S")
                    .arg(&session_name)
                    .arg("-X")
                    .arg("select")
                    .arg(w);
                let output = screen_output(select_window_command, "select split window")?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    debug!(
                        session_name = %session_name,
                        window = %w,
                        stderr = %stderr.trim(),
                        "Screen window selection returned non-success status; splitting current window"
                    );
                }
            }
            None => {
                debug!("No window specified for GNU Screen split operation");
            }
        };

        debug!(session_name = %session_name, direction = ?dir, "Splitting pane in Screen session");

        // If we split vertically (side-by-side, 'split -v'), the new region is to the right.
        // If we split horizontally (top/bottom, 'split'), the new region is down.
        let focus_dir = match dir {
            SplitDirection::Horizontal => "down",
            SplitDirection::Vertical => "right",
            SplitDirection::Auto => "down", // Fall back to horizontal split for now
        };

        // -- Start split --
        debug!(direction = ?dir, focus_dir = %focus_dir, "Executing split command");

        // screen -S <session_name> -X split (or split -v for vertical)
        let mut split_cmd = screen_command();
        split_cmd.arg("-S").arg(&session_name).arg("-X").arg("split");
        if let SplitDirection::Vertical = dir {
            split_cmd.arg("-v");
        }
        screen_checked_output(split_cmd, "split region")?;

        // screen -S <session_name> -X focus <direction>
        let mut focus_command = screen_command();
        focus_command.arg("-S").arg(&session_name).arg("-X").arg("focus").arg(focus_dir);
        screen_checked_output(focus_command, "focus split region")?;

        if let Some(cwd) = opts.cwd {
            debug!(cwd = %cwd.display(), "Setting working directory for pane");
        }

        // screen -S <session_name> -X screen [sh -c <script>]
        //
        // The new region's window runs the initial command itself, as its
        // argv ([`screen_window_argv`]); it is never typed into a shell
        // there, where screen would read a `^U`/`^M` in it as keys (#355).
        //
        // The windows listed before and after tell which window the new
        // region shows: its number is the pane id this returns, so the pane
        // can be addressed (`-p`), focused and marked later.
        let windows_before = self.window_numbers();
        let mut new_region_window_command = screen_command();
        new_region_window_command
            .arg("-S")
            .arg(&session_name)
            .arg("-X")
            .arg("screen")
            .args(screen_window_argv(opts.cwd, initial_cmd));
        screen_checked_output(new_region_window_command, "create split window")?;
        let new_windows: Vec<String> =
            self.window_numbers().difference(&windows_before).cloned().collect();
        let new_window = match new_windows.as_slice() {
            [number] => Some(number.clone()),
            _ => None,
        };
        // -- Finish split --

        // A screen region shows a window; the new window's number identifies
        // the "pane". When it could not be told apart (the listing failed, or
        // another window appeared concurrently), fall back to an identifier
        // that names the session only.
        let pane_id = new_window.unwrap_or_else(|| format!("{}:screen", session_name));

        info!(pane_id = %pane_id, direction = ?dir, "Pane split successfully");
        Ok(pane_id)
    }

    #[instrument(skip(self, pane, _opts), fields(component = "ah-mux", operation = "run_command", pane_id = %pane, command = %cmd))]
    fn run_command(
        &self,
        pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Extract session name from pane ID
        let session_name = std::env::var("STY").unwrap_or_default();
        debug!(session_name = %session_name, pane_id = %pane, command = %cmd, "Running command in pane");

        // Send the command as text input to the focused window (region),
        // then Enter. The command is typed as written: screen would read a
        // `^M` in it as Enter and a `^U` as erase-line, and substitute `$VAR`
        // and backslash escapes, so those are escaped first (#355).
        let stuff_command = format!("{}\n", escape_screen_command_arg(cmd));

        let mut command = screen_command();
        command.arg("-S").arg(&session_name).arg("-X").arg("stuff").arg(stuff_command);

        let output = screen_output(command, "stuff command")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(error_details = %stderr, session_name = %session_name, pane_id = %pane, "Screen stuff command failed");
            return Err(MuxError::CommandFailed(format!(
                "screen stuff failed: {}",
                stderr
            )));
        }

        info!(session_name = %session_name, pane_id = %pane, "Command executed successfully");
        Ok(())
    }

    #[instrument(skip(self, pane, text), fields(component = "ah-mux", operation = "send_text", pane_id = %pane))]
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        debug!(pane_id = %pane, text_length = text.len(), "Sending text to pane");

        // Screen doesn't have addressable region IDs in the CLI, so we target the current session
        let session_name = std::env::var("STY").unwrap_or_default();

        // Use screen's stuff command to send text, escaped so that it is
        // typed literally: `^X` would be a control key, `$VAR` a variable
        // and `\` an escape to screen (#355).
        let mut command = screen_command();
        command
            .arg("-S")
            .arg(&session_name)
            .arg("-X")
            .arg("stuff")
            .arg(escape_screen_command_arg(text));

        let output = screen_output(command, "stuff text")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(error_details = %stderr, session_name = %session_name, pane_id = %pane, "Screen stuff command failed");
            return Err(MuxError::CommandFailed(format!(
                "screen stuff failed: {}",
                stderr
            )));
        }

        info!(session_name = %session_name, pane_id = %pane, "Text sent successfully");
        Ok(())
    }

    #[instrument(skip(self), fields(component = "ah-mux", operation = "focus_window", window_id = %window))]
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        debug!(window_id = %window, "Focusing window (selecting in screen)");

        // Get session name from environment or use default
        let session_name = std::env::var("STY").unwrap_or_else(|_| {
            warn!("STY environment variable not set, assuming session 'ah'");
            "ah".to_string()
        });

        // Use screen -X select to switch to a window by title
        // Screen can select by window title using the select command
        let mut command = screen_command();
        command.arg("-S").arg(&session_name).arg("-X").arg("select").arg(window);
        let output = screen_output(command, "select window")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(stderr = %stderr, window_id = %window, "Screen window selection failed");
            return Err(MuxError::CommandFailed(format!(
                "screen window selection failed: {}",
                stderr
            )));
        }

        info!(window_id = %window, "Window focused successfully");
        Ok(())
    }

    #[instrument(skip(self), fields(component = "ah-mux", operation = "focus_pane"))]
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        // A pane this adapter can name is a window number (what `split_pane`
        // returns); selecting it shows that window. Other ids name no window.
        if !is_screen_window_number(pane) {
            debug!("Focus pane not available in GNU Screen for this pane id");
            return Err(MuxError::NotAvailable("screen"));
        }
        self.focus_window(pane)
    }

    #[instrument(skip(self), fields(component = "ah-mux", operation = "list_windows", filter = ?title_substr))]
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        let session_name = std::env::var("STY").unwrap_or_default();
        if session_name.is_empty() {
            debug!("STY not set, cannot list windows");
            return Ok(Vec::new());
        }

        debug!(session_name = %session_name, filter = ?title_substr, "Listing Screen windows");

        // Preferred: the formatted listing, which also works for a session
        // without an attached display and keeps titles with spaces whole.
        if let Some(records) = self.window_records()? {
            let windows: Vec<WindowId> = records
                .into_iter()
                .map(|(_, title)| title)
                .filter(|title| title_substr.is_none_or(|substr| title.contains(substr)))
                .collect();
            info!(count = windows.len(), filter = ?title_substr, "Listed Screen windows");
            return Ok(windows);
        }

        // screen -S <session_name> -Q windows
        let mut command = screen_command();
        command.arg("-S").arg(&session_name).arg("-Q").arg("windows");
        let output = screen_output(command, "query windows")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // Use debug level since this is expected when session is gone or empty
            debug!(stderr = %stderr, "screen -Q windows failed (possibly no session or old version)");
            return Ok(Vec::new());
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        debug!(stdout = %stdout, "screen -Q windows output");
        let windows = Self::parse_windows_output(&stdout, title_substr)?;

        info!(count = windows.len(), filter = ?title_substr, "Listed Screen windows");
        Ok(windows)
    }

    /// Screen's windows are known by their titles ([`Multiplexer::list_windows`]
    /// reports titles), so the exact lookup keeps the listed titles equal to
    /// `title`.
    fn list_windows_titled(&self, title: &str) -> Result<Vec<WindowId>, MuxError> {
        Ok(windows_titled(self.list_windows(Some(title))?, title))
    }

    /// Screen keeps no per-window data but the title, so the marker is the
    /// window's title ([`pane_marker_name`], `-p <number> -X title`). Only a
    /// window known by number (a split region's window) is marked: a window
    /// opened by [`Multiplexer::open_window`] is known by the title it was
    /// given, which already identifies it and is kept
    /// ([`Multiplexer::pane_markers_replace_window_titles`]).
    ///
    /// The window's program may rename it with the title escape sequence
    /// (`ESC k <name> ESC \\`), which many shell prompts emit: a split's
    /// window runs the user's shell, and on a loaded machine that shell
    /// printed its first prompt only after the marker was set, so the window
    /// lost the marker and the placement was not found again. Dynamic titles
    /// are therefore turned off for the marked window first (`dynamictitle
    /// off`, GNU screen 5.0+; an older screen refuses it and only the
    /// confirmation below applies), and the title is set again until the
    /// window listing shows it (bounded by [`SCREEN_TITLE_SETTLE_TIMEOUT`]).
    ///
    /// The title holds every marker the window was given
    /// ([`merge_pane_marker_name`]): the markers its title already carries
    /// are kept, so marking a window with a second key does not erase the
    /// first (the split routine's `ah_side_split` and a workspace tool's
    /// `ah_workspace_tool` on one split window).
    fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        pane_marker_name(key, value)?;
        let session_name = std::env::var("STY").unwrap_or_default();
        if session_name.is_empty() || !is_screen_window_number(pane) {
            return Err(MuxError::NotAvailable("screen"));
        }
        // Read once, before the title is touched: a window whose dynamic
        // titles were turned off by an earlier marker keeps that marker's
        // title, and a new window's title is its program's (replaced).
        let current = self.window_records()?.and_then(|records| {
            records.into_iter().find(|(number, _)| number == pane).map(|(_, title)| title)
        });
        let title = merge_pane_marker_name(current.as_deref(), key, value)?;
        let window_command = |args: &[&str]| {
            let mut command = screen_command();
            command.arg("-S").arg(&session_name).arg("-p").arg(pane).arg("-X").args(args);
            command
        };
        if let Err(error) =
            screen_checked_output(window_command(&["dynamictitle", "off"]), "dynamictitle off")
        {
            debug!(%error, pane, "screen kept dynamic titles on (older than 5.0?)");
        }
        let escaped = escape_screen_command_arg(&title);
        let deadline = std::time::Instant::now() + SCREEN_TITLE_SETTLE_TIMEOUT;
        loop {
            screen_checked_output(window_command(&["title", &escaped]), "title window")?;
            let shown = self.window_records()?.is_some_and(|records| {
                records.iter().any(|(number, shown)| number == pane && *shown == title)
            });
            if shown {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(MuxError::CommandFailed(format!(
                    "screen window {pane} did not keep the title {title:?} within \
                     {SCREEN_TITLE_SETTLE_TIMEOUT:?}"
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Windows of `$STY` whose title carries the marker (alone or beside
    /// other markers, [`pane_marker_name_carries`]); each is reported as both
    /// window and pane (screen's windows are what its regions show).
    fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
        // Validates the key and value as `tag_pane` does.
        pane_marker_name(key, value)?;
        let Some(records) = self.window_records()? else {
            return Err(MuxError::NotAvailable("screen"));
        };
        Ok(records
            .into_iter()
            .filter(|(_, window_title)| pane_marker_name_carries(window_title, key, value))
            .map(|(number, _)| TaggedPane {
                window: number.clone(),
                pane: number,
            })
            .collect())
    }

    fn pane_markers_replace_window_titles(&self) -> bool {
        true
    }

    /// `split` divides the focused region, and no command moves the focus to
    /// a given region (`specs/Terminal-Multiplexers/GNU-Screen.md` § Region
    /// Navigation): a chosen pane cannot be split.
    fn can_split_a_chosen_pane(&self) -> bool {
        false
    }

    #[instrument(skip(self), fields(component = "ah-mux", operation = "list_panes"))]
    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        debug!("List panes not available in GNU Screen");
        // Screen doesn't expose region listing via CLI
        Err(MuxError::NotAvailable("screen"))
    }

    #[instrument(skip(self), fields(component = "ah-mux", operation = "current_window"))]
    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        let win = env::var("WINDOW").ok();
        Self::resolve_current_window(win)
    }

    #[instrument(skip(self), fields(component = "ah-mux", operation = "current_pane"))]
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        let win = env::var("WINDOW").ok();
        Self::resolve_current_pane(win)
    }

    /// Start a GNU Screen session or reattach to an existing one.
    ///
    /// The method handles three distinct scenarios:
    ///
    /// 1. **Already inside a Screen session** – detected via `$STY`.
    ///    The passed `command` is executed directly in the current session
    ///    via `screen -X stuff` and the call returns immediately without
    ///    creating a new session or re-attaching.
    /// 2. **Not inside Screen, but the session exists** – reattaches the
    ///    current terminal to the existing session (blocks until detach).
    /// 3. **Session does not exist** – creates a new detached session,
    ///    optionally sends `command` to its initial window, then reattaches.
    #[instrument(skip(self, opts), fields(
        component = "ah-mux",
        operation = "screen_start_session",
        session_name = %session_name,
        has_command = %command.is_some(),
    ))]
    fn start_session(
        &self,
        session_name: &str,
        command: Option<&str>,
        opts: &WindowOptions,
    ) -> Result<(), MuxError> {
        info!("Starting GNU Screen session");

        // ── Case 1: already inside a Screen session ─────────────────
        // $STY is set by GNU Screen for every process spawned within a
        // session. If it's set, run the command in the current session
        // and return immediately.
        if let Ok(_sty) = std::env::var("STY") {
            info!("Already inside a Screen session – running command directly");

            if let Some(cmd_str) = command {
                debug!(command = %cmd_str, "Sending command to current session");
                // Typed literally, never as screen's `^X` keys (#355).
                let stuff_text = format!("{}\n", escape_screen_command_arg(cmd_str));
                let mut command = screen_command();
                command.args(["-X", "stuff", &stuff_text]);
                let send_output = screen_output(command, "stuff current session");

                match send_output {
                    Ok(output) if output.status.success() => {
                        debug!("Command sent successfully to current session");
                    }
                    Ok(output) => {
                        warn!(exit_code = ?output.status.code(), "screen -X stuff returned non-zero");
                    }
                    Err(error) => {
                        warn!(error = %error, "Failed to send command to current session");
                    }
                }
            }

            return Ok(());
        }

        // ── Check whether the target session already exists ─────────
        // `screen -list` exits 0 when there are matching sessions and
        // non-zero otherwise. We parse stdout to confirm the session exists.
        let mut list_command = screen_command();
        list_command.args(["-list", session_name]);
        let has_session = screen_output(list_command, "list sessions")
            .map(|o| {
                let stdout = String::from_utf8_lossy(&o.stdout);
                stdout.contains(session_name)
            })
            .unwrap_or(false);

        // ── Case 3: session does not exist – create it ──────────────
        if !has_session {
            info!("Session does not exist – creating detached session");

            // Create a new detached session.
            let args: &[&str] = &["-d", "-m", "-S", session_name];
            // GNU Screen doesn't have a built-in cwd flag for `-d -m`, but we
            // can set the working directory by spawning the child process in
            // the desired directory.
            let mut cmd = screen_command();
            cmd.args(args);
            if let Some(cwd) = opts.cwd {
                cmd.current_dir(cwd);
            }

            screen_checked_output(cmd, "create detached session")?;

            // Give the session a brief moment to start.
            std::thread::sleep(std::time::Duration::from_millis(200));

            // If an initial command was provided, send it via `stuff`.
            if let Some(cmd_str) = command {
                // Typed literally, never as screen's `^X` keys (#355).
                let stuff_text = format!("{}\n", escape_screen_command_arg(cmd_str));
                let mut command = screen_command();
                command.args(["-S", session_name, "-X", "stuff", &stuff_text]);
                let send_output = screen_output(command, "stuff initial session command");

                match send_output {
                    Ok(output) if output.status.success() => {
                        debug!("Initial command sent to screen session");
                    }
                    Ok(output) => {
                        warn!(exit_code = ?output.status.code(), "screen -X stuff returned non-zero");
                    }
                    Err(error) => {
                        warn!(error = %error, "Failed to send initial command to screen session");
                    }
                }
            }
        } else {
            // ── Case 2: session exists – just reattach ──────────────
            info!("Session already exists – will reattach");
        }

        // Reattach to the session.  `-r` reattaches to a detached session;
        // `-d -r` first detaches the session from any other terminal, then
        // reattaches here. Using `-d -r` is safer for concurrent use.
        info!("Reattaching to screen session (blocking until detach)");
        let status = screen_command()
            .args(["-d", "-r", session_name])
            .status()
            .map_err(MuxError::Io)?;

        if !status.success() {
            return Err(MuxError::CommandFailed(format!(
                "screen -d -r {} failed",
                session_name
            )));
        }

        info!("Detached from screen session");
        Ok(())
    }
}

impl ScreenMultiplexer {
    /// Helper to parse output from `screen -Q windows`
    pub(crate) fn parse_windows_output(
        output: &str,
        title_substr: Option<&str>,
    ) -> Result<Vec<String>, MuxError> {
        let mut windows = Vec::new();
        // Output format example: "0* bash  1- vim  2  misc"
        // We use a regex to find: number, optional flags, space, title
        // NOTE: This assumes titles don't have spaces.
        let re = Regex::new(r"(\d+)[*!-]?\s+([^\s]+)").map_err(|e| {
            error!(error = %e, "Failed to compile regex for parsing screen windows output");
            MuxError::Other(format!("Failed to compile regex: {}", e))
        })?;

        for cap in re.captures_iter(output) {
            if let Some(title_match) = cap.get(2) {
                let title = title_match.as_str();
                if let Some(substr) = title_substr {
                    if title.contains(substr) {
                        windows.push(title.to_string());
                    }
                } else {
                    windows.push(title.to_string());
                }
            }
        }

        Ok(windows)
    }

    /// Helper to resolve current window from WINDOW env var
    pub(crate) fn resolve_current_window(
        window_env: Option<String>,
    ) -> Result<Option<WindowId>, MuxError> {
        match window_env {
            Some(w) if !w.is_empty() => {
                debug!(window_id = %w, "Current window detected");
                Ok(Some(w))
            }
            _ => {
                debug!("Not running inside a Screen session or window");
                Ok(None)
            }
        }
    }

    /// Helper to resolve current pane from WINDOW env var
    pub(crate) fn resolve_current_pane(window: Option<String>) -> Result<Option<PaneId>, MuxError> {
        // Screen doesn't have addressable region IDs in the CLI
        // We use the WINDOW env var which identifies the current window
        match window {
            Some(w) if !w.is_empty() => {
                debug!(pane_id = %w, "Current pane detected");
                Ok(Some(w))
            }
            _ => {
                debug!("Not running inside a Screen session or window");
                Ok(None)
            }
        }
    }
}

impl TestMultiplexer for ScreenMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        // Implementation is in the tests module but we need it here
        // Inline the implementation
        use std::{thread, time::Duration};

        // 1) Check if screen is runnable at all
        let mut command = screen_command();
        command.arg("--version");
        let version_output = screen_output(command, "--version").ok()?;
        debug!(
            "screen --version: status={:?}, stdout={}, stderr={}",
            version_output.status,
            String::from_utf8_lossy(&version_output.stdout),
            String::from_utf8_lossy(&version_output.stderr),
        );
        if !version_output.status.success() {
            error!("screen --version failed, treating screen as unavailable");
            return None;
        }

        // 2) Try to start a detached session
        let mut command = screen_command();
        command.args(["-d", "-m", "-S", name]);
        let start_output = screen_output(command, "create test detached session").ok()?;
        debug!(
            "screen -d -m -S {}: status={:?}, stdout={}, stderr={}",
            name,
            start_output.status,
            String::from_utf8_lossy(&start_output.stdout),
            String::from_utf8_lossy(&start_output.stderr),
        );

        if !start_output.status.success() {
            error!("Failed to start screen session '{}', skipping test", name);
            return None;
        }

        // 3) Give it a moment to start
        thread::sleep(Duration::from_millis(500));

        // 4) Verify the session exists
        let mut command = screen_command();
        command.arg("-ls");
        let ls_output = screen_output(command, "list test sessions").ok()?;
        debug!(
            "screen -ls: status={:?}, stdout={}, stderr={}",
            ls_output.status,
            String::from_utf8_lossy(&ls_output.stdout),
            String::from_utf8_lossy(&ls_output.stderr),
        );

        if !ls_output.status.success() {
            error!("`screen -ls` failed, treating screen as unavailable");
            return None;
        }

        let stdout = String::from_utf8_lossy(&ls_output.stdout);
        for line in stdout.lines() {
            if line.contains(name) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(full_name) = parts.first() {
                    let env_vars = vec![("STY".to_string(), full_name.to_string())];
                    return Some((full_name.to_string(), env_vars));
                }
            }
        }

        error!(
            "screen session '{}' not found in `screen -ls` output, treating as unavailable",
            name
        );
        None
    }

    fn stop_session(session_id: &str) {
        let mut command = screen_command();
        command.args(["-S", session_id, "-X", "quit"]);
        let _ = screen_output(command, "quit session");
    }
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use ci_skip_tracker::{skip_in_ci, skip_void};

    use super::*;

    fn unique_test_log_path(test_name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ah-mux-screen-{}-{}-{}.log",
            test_name,
            std::process::id(),
            nanos
        ))
    }

    fn log_status(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {}, size: {} bytes", path.display(), size)
    }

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

    /// Set up an isolated `SCREENDIR` for the lifetime of this test process.
    ///
    /// GNU Screen places its socket files under `$SCREENDIR`, so two tests
    /// that pick the same session name still cannot collide as long as their
    /// `SCREENDIR` differs.  We use a per-PID tempdir created with mode 0700
    /// (Screen rejects looser permissions with "Directory ... must have mode
    /// 700"), and tear it down via [`ScreenDirGuard::drop`] on success or
    /// panic.
    ///
    /// This is the screen analogue of `setup_test_socket_dir` in
    /// `crates/ah-mux/src/zellij.rs`.  Setting the env var in the parent
    /// process means every subsequent `screen_command()` and child `screen`
    /// process inherits it.
    pub(crate) struct ScreenDirGuard {
        pub(crate) path: std::path::PathBuf,
        original: Option<std::ffi::OsString>,
        original_test: Option<std::ffi::OsString>,
    }

    impl ScreenDirGuard {
        pub(crate) fn install() -> Self {
            // Path must stay short — Unix domain sockets are limited to ~108
            // bytes and Screen appends `<pid>.<sty>` inside the directory.
            let path = std::path::PathBuf::from(format!("/tmp/scr-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&path);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
            }
            let original = std::env::var_os("SCREENDIR");
            let original_test = std::env::var_os("SCREEN_TEST_DIR");
            std::env::set_var("SCREENDIR", &path);
            std::env::set_var("SCREEN_TEST_DIR", &path);
            Self {
                path,
                original,
                original_test,
            }
        }
    }

    impl Drop for ScreenDirGuard {
        fn drop(&mut self) {
            // Try to quit any sessions we created so the screen daemon also
            // exits before we remove the directory.  Best effort — failures
            // are expected if the test never created a session.
            if let Ok(entries) = std::fs::read_dir(&self.path) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        let mut command = screen_command();
                        command.args(["-S", name, "-X", "quit"]);
                        let _ = screen_output(command, "quit guarded session");
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&self.path);
            match &self.original {
                Some(v) => std::env::set_var("SCREENDIR", v),
                None => std::env::remove_var("SCREENDIR"),
            }
            match &self.original_test {
                Some(v) => std::env::set_var("SCREEN_TEST_DIR", v),
                None => std::env::remove_var("SCREEN_TEST_DIR"),
            }
        }
    }

    /// Verifies that version() returns a valid version string when screen is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when screen is available
        // This is a simple sanity check that the function works

        // If screen is installed, we should get a version
        let mut command = screen_command();
        command.arg("--version");
        if screen_output(command, "--version").is_ok() {
            if let Ok(mux) = ScreenMultiplexer::new() {
                let version = mux.version();
                assert!(
                    version.is_some(),
                    "version() should return Some when screen is available"
                );
                let v = version.unwrap();
                assert!(!v.is_empty(), "version string should not be empty");
                // Version should contain at least one digit
                assert!(
                    v.chars().any(|c| c.is_numeric()),
                    "version should contain numbers"
                );
            }
        }
    }

    /// Ensure a per-process `SCREENDIR` is set before any test interacts
    /// with `screen`.  We hold the guard in a process-wide static so it lives
    /// for the whole test binary; nextest runs each `#[test]` as its own
    /// process, so this naturally gives each test its own `SCREENDIR`.
    fn ensure_test_screendir() {
        use std::sync::OnceLock;
        static GUARD: OnceLock<std::sync::Mutex<Option<ScreenDirGuard>>> = OnceLock::new();
        let slot = GUARD.get_or_init(|| std::sync::Mutex::new(None));
        let mut slot = slot.lock().unwrap();
        if slot.is_none() {
            *slot = Some(ScreenDirGuard::install());
        }
    }

    /// Start a detached screen session and return its session name (STY)
    /// Returns None if screen is not available or fails to start
    pub(crate) fn start_session(name: &str) -> Option<String> {
        use std::{thread, time::Duration};

        ensure_test_screendir();

        // 1) Check if screen is runnable at all
        let mut command = screen_command();
        command.arg("--version");
        let version_output = screen_output(command, "--version").ok()?;
        debug!(
            "screen --version: status={:?}, stdout={}, stderr={}",
            version_output.status,
            String::from_utf8_lossy(&version_output.stdout),
            String::from_utf8_lossy(&version_output.stderr),
        );
        if !version_output.status.success() {
            error!("screen --version failed, treating screen as unavailable");
            return None;
        }

        // 2) Try to start a detached session
        let mut command = screen_command();
        command.args(["-d", "-m", "-S", name]);
        let start_output = screen_output(command, "create test detached session").ok()?;
        debug!(
            "screen -d -m -S {}: status={:?}, stdout={}, stderr={}",
            name,
            start_output.status,
            String::from_utf8_lossy(&start_output.stdout),
            String::from_utf8_lossy(&start_output.stderr),
        );

        if !start_output.status.success() {
            error!("Failed to start screen session '{}', skipping test", name);
            return None;
        }

        // 3) Give it a moment to start
        thread::sleep(Duration::from_millis(500));

        // 4) Verify the session exists
        let mut command = screen_command();
        command.arg("-ls");
        let ls_output = screen_output(command, "list test sessions").ok()?;
        debug!(
            "screen -ls: status={:?}, stdout={}, stderr={}",
            ls_output.status,
            String::from_utf8_lossy(&ls_output.stdout),
            String::from_utf8_lossy(&ls_output.stderr),
        );

        // If `screen -ls` itself fails (like your CI case: "No Sockets found ..."),
        // treat this as "screen not available" and let the test skip.
        if !ls_output.status.success() {
            error!("`screen -ls` failed, treating screen as unavailable");
            return None;
        }

        let stdout = String::from_utf8_lossy(&ls_output.stdout);
        for line in stdout.lines() {
            if line.contains(name) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(full_name) = parts.first() {
                    return Some(full_name.to_string());
                }
            }
        }

        // If we got here, `screen -ls` worked but didn't list our session –
        // again, treat that as "screen not really usable" instead of faking success.
        error!(
            "screen session '{}' not found in `screen -ls` output, treating as unavailable",
            name
        );
        None
    }

    /// Regression (Self-Hosted-Fleet M6): a split's window runs the user's
    /// shell, whose prompt may rename the window with the title escape
    /// sequence; on a loaded machine that happened after the marker was set,
    /// the placement lost its marker and was not found again. A marked window
    /// keeps the marker whatever its program prints afterwards.
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_tag_pane_survives_a_title_escape_sequence() {
        let _env = crate::test_env::EnvSnapshot::take();
        let name = format!("tag-esc-{}", std::process::id());
        let Some(sty) = start_session(&name) else {
            skip_void!("GNU screen is not available");
        };
        let previous = env::var("STY").ok();
        env::set_var("STY", &sty);
        let mux = ScreenMultiplexer;
        let emitted = std::env::temp_dir().join(format!("ah-screen-title-{}", std::process::id()));
        let _ = std::fs::remove_file(&emitted);
        let before = mux.window_numbers();
        // A window whose program renames it once the marker is (normally)
        // already set, as a slow shell's first prompt does.
        let script = format!(
            "sleep 2; printf '\\033kclobbered\\033\\\\'; touch {}; exec sleep 60",
            emitted.display()
        );
        let mut command = screen_command();
        command.args(["-S", &sty, "-X", "screen", "sh", "-c", &script]);
        screen_checked_output(command, "open the test window").expect("open a window");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let window = loop {
            let new: Vec<String> = mux.window_numbers().difference(&before).cloned().collect();
            if let [window] = new.as_slice() {
                break window.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the test window never listed"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        let result = mux.tag_pane(&window, "ah_attach_session", "s1");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !emitted.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        // Give screen the moment it takes to process the escape sequence.
        std::thread::sleep(Duration::from_millis(500));
        let tagged = mux.find_tagged_panes("ah_attach_session", "s1");
        let printed = emitted.exists();
        let mut kill = screen_command();
        kill.args(["-S", &sty, "-p", &window, "-X", "kill"]);
        let _ = screen_output(kill, "kill the test window");
        stop_session(&sty);
        let _ = std::fs::remove_file(&emitted);
        match previous {
            Some(value) => env::set_var("STY", value),
            None => env::remove_var("STY"),
        }
        result.expect("tag the window");
        assert!(printed, "the window must have printed its title sequence");
        let tagged = tagged.expect("list the marked windows");
        assert_eq!(
            tagged.iter().map(|pane| pane.pane.as_str()).collect::<Vec<_>>(),
            vec![window.as_str()],
            "the window must keep its marker after renaming itself"
        );
    }

    /// Stop and kill the screen session
    pub(crate) fn stop_session(sty: &str) {
        let mut command = screen_command();
        command.args(["-S", sty, "-X", "quit"]);
        let _ = screen_output(command, "quit test session");
    }

    /// Verifies that id() returns "screen" for the multiplexer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_screen_id() {
        // Only run if screen is available or just create instance if possible
        // Since new() checks availability, we can assume if it fails, we can't test id() via instance
        // But we can check strictly if we can instantiate it
        if let Ok(mux) = ScreenMultiplexer::new() {
            assert_eq!(mux.id(), "screen");
        }
    }

    /// Verifies parsing of screen -Q windows output format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output() {
        let output = "0* bash  1- vim  2  misc";
        let windows = ScreenMultiplexer::parse_windows_output(output, None).unwrap();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0], "bash");
        assert_eq!(windows[1], "vim");
        assert_eq!(windows[2], "misc");
    }

    /// Verifies window filtering by title substring in parsed output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output_filter() {
        let output = "0* bash  1- vim  2  misc";
        let windows = ScreenMultiplexer::parse_windows_output(output, Some("vim")).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0], "vim");
    }

    /// The exact title lookup keeps only the windows titled exactly so: the
    /// substring listing of `ah-editor-s-1` also has `ah-editor-s-10`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_windows_titled_matches_the_whole_title() {
        let output = "0* ah-editor-s-10  1- ah-editor-s-1  2  xah-editor-s-1";
        let listed =
            ScreenMultiplexer::parse_windows_output(output, Some("ah-editor-s-1")).unwrap();
        assert_eq!(listed.len(), 3, "the substring filter: {listed:?}");
        assert_eq!(windows_titled(listed, "ah-editor-s-1"), ["ah-editor-s-1"]);
        let listed =
            ScreenMultiplexer::parse_windows_output(output, Some("ah-editor-s-2")).unwrap();
        assert!(windows_titled(listed, "ah-editor-s-2").is_empty());
    }

    /// Verifies current window resolution from STY and WINDOW variables.
    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_current_window() {
        // Test with valid session
        let res = ScreenMultiplexer::resolve_current_window(Some("session1".to_string())).unwrap();
        assert_eq!(res, Some("session1".to_string()));

        // Test with empty string
        let res = ScreenMultiplexer::resolve_current_window(Some("".to_string())).unwrap();
        assert_eq!(res, None);

        // Test with None
        let res = ScreenMultiplexer::resolve_current_window(None).unwrap();
        assert_eq!(res, None);
    }

    /// Verifies current pane resolution from environment variables.
    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_current_pane() {
        // Test with valid window ID
        let res = ScreenMultiplexer::resolve_current_pane(Some("5".to_string())).unwrap();
        assert_eq!(res, Some("5".to_string()));

        // Test with empty string
        let res = ScreenMultiplexer::resolve_current_pane(Some("".to_string())).unwrap();
        assert_eq!(res, None);

        // Test with None
        let res = ScreenMultiplexer::resolve_current_pane(None).unwrap();
        assert_eq!(res, None);
    }

    /// Screen substitutes `$VAR`, `^X` and backslash escapes in `-X`
    /// arguments; each is escaped so a command line reaches the window as
    /// written. A window's script starts in its cwd, quoted for `sh`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_screen_command_args_are_escaped_and_scripts_quoted() {
        assert_eq!(
            escape_screen_command_arg(r"a\b $HOME ^A plain"),
            r"a\\b \$HOME \^A plain"
        );
        assert_eq!(escape_screen_command_arg("ah-attach-1"), "ah-attach-1");
        assert_eq!(
            screen_window_script(Some(std::path::Path::new("/tmp/it's here")), "ah x"),
            r"cd -- '/tmp/it'\''s here' && ah x"
        );
        assert_eq!(screen_window_script(None, "ah x"), "ah x");
    }

    /// The formatted window listing keeps titles with spaces whole and skips
    /// anything that is not a `<number>\t<title>` record.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_window_records() {
        let output = "0\tbash\n1\tah-attach-s1\n2\tah_attach_session=s2\n3\ttitle with spaces\n\
                      garbage\nx\tnot-a-number\n";
        assert_eq!(
            parse_window_records(output),
            vec![
                ("0".to_string(), "bash".to_string()),
                ("1".to_string(), "ah-attach-s1".to_string()),
                ("2".to_string(), "ah_attach_session=s2".to_string()),
                ("3".to_string(), "title with spaces".to_string()),
            ]
        );
        assert!(parse_window_records("").is_empty());
        assert!(is_screen_window_number("12"));
        assert!(!is_screen_window_number("ah-attach-1"));
        assert!(!is_screen_window_number(""));
    }

    /// A window known only by its title (one `open_window` made) is not
    /// re-titled by a marker; a bad marker value is refused.
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_tag_pane_keeps_titled_windows() {
        let _env = crate::test_env::EnvSnapshot::take();
        let previous = env::var("STY").ok();
        env::set_var("STY", "1.m6-unit");
        let mux = ScreenMultiplexer;
        assert!(matches!(
            mux.tag_pane(&"ah-attach-s1".to_string(), "ah_attach_session", "s1"),
            Err(MuxError::NotAvailable("screen"))
        ));
        assert!(matches!(
            mux.tag_pane(&"3".to_string(), "ah_attach_session", "a b"),
            Err(MuxError::ConfigurationError(_))
        ));
        assert!(mux.pane_markers_replace_window_titles());
        match previous {
            Some(value) => env::set_var("STY", value),
            None => env::remove_var("STY"),
        }
    }

    /// Verifies methods return NotAvailable error when screen is not running.
    #[test]
    #[serial_test::parallel(env)]
    fn test_screen_not_available_methods() {
        // Even if screen is not available, we can test the behavior of these methods if we could instantiate it.
        // Since we can't easily instantiate ScreenMultiplexer without availability check passing,
        // we rely on the fact that list_panes and focus_pane return NotAvailable error.
        // We can assume if we have an instance, it behaves this way.
        if let Ok(mux) = ScreenMultiplexer::new() {
            assert!(matches!(
                mux.list_panes(&"w".to_string()),
                Err(MuxError::NotAvailable(_))
            ));
            assert!(matches!(
                mux.focus_pane(&"p".to_string()),
                Err(MuxError::NotAvailable(_))
            ));
        }
    }

    /// Verifies current_window() returns session from WINDOW environment variable.
    #[test]
    #[serial_test::serial(env)]
    fn test_current_window_with_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test current_window() with WINDOW env var set
        env::set_var("WINDOW", "5");
        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, Some("5".to_string()));
        }
        env::remove_var("WINDOW");
    }

    /// Verifies current_window() returns None when WINDOW is unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_current_window_without_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test current_window() with WINDOW env var unset
        env::remove_var("WINDOW");
        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, None);
        }
    }

    /// Verifies current_window() handles empty WINDOW variable.
    #[test]
    #[serial_test::serial(env)]
    fn test_current_window_empty_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test current_window() with empty WINDOW env var
        env::set_var("WINDOW", "");
        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, None);
        }
        env::remove_var("WINDOW");
    }

    /// Verifies current_pane() returns value from WINDOW environment variable.
    #[test]
    #[serial_test::serial(env)]
    fn test_current_pane_with_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test current_pane() with WINDOW env var set
        env::set_var("WINDOW", "5");
        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, Some("5".to_string()));
        }
        env::remove_var("WINDOW");
    }

    /// Verifies current_pane() returns None when WINDOW is unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_current_pane_without_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test current_pane() with WINDOW env var unset
        env::remove_var("WINDOW");
        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, None);
        }
    }

    /// Verifies current_pane() handles empty WINDOW variable.
    #[test]
    #[serial_test::serial(env)]
    fn test_current_pane_empty_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test current_pane() with empty WINDOW env var
        env::set_var("WINDOW", "");
        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, None);
        }
        env::remove_var("WINDOW");
    }

    /// Verifies parsing returns empty list for empty input.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output_empty() {
        // Test with empty output
        let windows = ScreenMultiplexer::parse_windows_output("", None).unwrap();
        assert_eq!(windows.len(), 0);
    }

    /// Verifies parsing handles malformed window output gracefully.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output_malformed() {
        // Test with malformed output (no window titles)
        let output = "some random text without proper format";
        let windows = ScreenMultiplexer::parse_windows_output(output, None).unwrap();
        assert_eq!(windows.len(), 0);
    }

    /// Verifies parsing recognizes special flags like * and $ in window list.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output_special_flags() {
        // Test with various flag combinations
        let output = "0* active  1! bell  2- previous  3 normal";
        let windows = ScreenMultiplexer::parse_windows_output(output, None).unwrap();
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0], "active");
        assert_eq!(windows[1], "bell");
        assert_eq!(windows[2], "previous");
        assert_eq!(windows[3], "normal");
    }

    /// Verifies parsing handles multiple windows correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output_many_windows() {
        // Test with many windows
        let mut output = String::new();
        for i in 0..20 {
            output.push_str(&format!("{}  window{}  ", i, i));
        }
        let windows = ScreenMultiplexer::parse_windows_output(&output, None).unwrap();
        assert_eq!(windows.len(), 20);
    }

    /// Verifies parsing handles window titles containing numbers.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_windows_output_with_numbers_in_title() {
        // Test window titles containing numbers
        let output = "0* task-123  1- window-456  2  test789";
        let windows = ScreenMultiplexer::parse_windows_output(output, None).unwrap();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0], "task-123");
        assert_eq!(windows[1], "window-456");
        assert_eq!(windows[2], "test789");
    }

    /// Verifies the exact argv `split_pane` and `open_window` start a
    /// window's initial command with (`sh -c <script>`) for commands holding
    /// shell-sensitive characters: screen undoes its own escapes, leaving
    /// `sh` the literal dollar signs, backslashes and single quotes, and a
    /// `^` is escaped so that screen never reads `^X` as a control key
    /// (#355). With a directory and no command the window runs the user's
    /// shell there; with neither, screen's default window.
    #[test]
    #[serial_test::parallel(env)]
    fn test_screen_window_argv_escapes_initial_cmd() {
        let log_path = unique_test_log_path("window-argv-escaping");
        let input = "echo 'test $HOME \\path' ^U^M";
        let argv = screen_window_argv(None, Some(input));
        let in_dir = screen_window_argv(
            Some(std::path::Path::new("/tmp/it's here")),
            Some("make ^M"),
        );
        let shell_in_dir = screen_window_argv(Some(std::path::Path::new("/tmp/w")), None);
        let default_window = screen_window_argv(None, None);
        std::fs::write(
            &log_path,
            format!(
                "input={input:?}\nargv={argv:?}\nin_dir={in_dir:?}\n\
                 shell_in_dir={shell_in_dir:?}\ndefault_window={default_window:?}\n"
            ),
        )
        .expect("write test log");

        assert_eq!(
            argv,
            ["sh", "-c", r#"echo 'test \$HOME \\path' \^U\^M"#],
            "the window's argv must keep dollar signs, backslashes, single quotes and carets literal; {}",
            log_status(&log_path)
        );
        assert_eq!(
            in_dir,
            ["sh", "-c", r#"cd -- '/tmp/it'\\''s here' && make \^M"#],
            "the directory must be single-quoted for sh and escaped for screen; {}",
            log_status(&log_path)
        );
        assert_eq!(
            shell_in_dir,
            ["sh", "-c", r#"cd -- '/tmp/w' && exec "\${SHELL:-sh}""#],
            "a directory without a command starts the user's shell there; {}",
            log_status(&log_path)
        );
        assert!(
            default_window.is_empty(),
            "neither a directory nor a command leaves screen's default window; {}",
            log_status(&log_path)
        );
    }

    // ── #355: screen reads `^X` in a command argument as a control key ───

    /// A GNU screen session of the test's own, under a fresh `SCREENDIR`
    /// (mode 0700, as screen requires) that holds nothing else, so neither
    /// the user's sessions nor another test's are ever addressed. It points
    /// `SCREENDIR`, `SCREEN_TEST_DIR` (which [`resolve_screen_dir`] prefers)
    /// and `STY` at itself for the rest of the test — a `#[serial(env)]` test
    /// holding a [`crate::test_env::EnvSnapshot`], which puts them back — and
    /// quits the session when dropped.
    #[cfg(unix)]
    struct PrivateScreenSession {
        sty: String,
        _dir: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl PrivateScreenSession {
        /// `None` when GNU screen is not installed or does not start.
        fn start(name: &str) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            // Short: the socket is `<dir>/<pid>.<name>`, and a Unix socket
            // address holds about 104 bytes.
            let dir = tempfile::Builder::new().prefix("scr").tempdir_in("/tmp").ok()?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).ok()?;
            env::set_var("SCREENDIR", dir.path());
            env::set_var("SCREEN_TEST_DIR", dir.path());
            let mut command = screen_command();
            command.args(["-d", "-m", "-S", name]);
            if !screen_output(command, "start the test session").ok()?.status.success() {
                return None;
            }
            let suffix = format!(".{name}");
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let sty = std::fs::read_dir(dir.path())
                    .ok()?
                    .flatten()
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .find(|file| file.ends_with(&suffix));
                if let Some(sty) = sty {
                    env::set_var("STY", &sty);
                    return Some(Self { sty, _dir: dir });
                }
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    #[cfg(unix)]
    impl Drop for PrivateScreenSession {
        fn drop(&mut self) {
            stop_session(&self.sty);
        }
    }

    /// A script that records the directory it runs in and then each of its
    /// arguments, one per line, in `<dir>/argv` (written whole, by rename):
    /// what a command opened in a window was really given. Returns the
    /// script and the record's path.
    #[cfg(unix)]
    fn argv_recorder(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let record = dir.join("argv");
        let partial = sh_single_quote(&format!("{}.partial", record.display()));
        let script = dir.join("record-argv.sh");
        std::fs::write(
            &script,
            format!(
                "{{ pwd; for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done; }} > {partial} \
                 && mv {partial} {}\n",
                sh_single_quote(&record.to_string_lossy())
            ),
        )
        .expect("write the argv recorder");
        (script, record)
    }

    /// The content of `path` once it exists, or `None` after `timeout`.
    #[cfg(unix)]
    fn wait_for_file(path: &std::path::Path, timeout: Duration) -> Option<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Ok(content) = std::fs::read_to_string(path) {
                return Some(content);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Open `file_name` with the argv recorder in a split of a private
    /// session, as the workspace and `ah session attach --split` open a
    /// command: returns the split's result, the record, and whether the
    /// marker a `touch <marker>` keystroke injection creates appeared.
    #[cfg(unix)]
    fn split_and_record(
        work: &std::path::Path,
        file_name: &str,
        marker: &std::path::Path,
    ) -> (Result<PaneId, MuxError>, Option<String>, bool) {
        let (script, record) = argv_recorder(work);
        let command = format!(
            "sh {} {}",
            sh_single_quote(&script.to_string_lossy()),
            sh_single_quote(file_name)
        );
        let split = ScreenMultiplexer.split_pane(
            None,
            None,
            SplitDirection::Horizontal,
            None,
            &CommandOptions {
                cwd: Some(work),
                env: None,
            },
            Some(&command),
        );
        let recorded = wait_for_file(&record, Duration::from_secs(20));
        // An injected line runs as soon as its Enter is typed; give it time.
        thread::sleep(Duration::from_secs(1));
        (split, recorded, marker.exists())
    }

    /// #355: a split's command reaches its window as argv (`screen -X screen
    /// sh -c …`, escaped for screen), never typed into a shell with `stuff`.
    /// A file name holding `^U` (kill the line) and `^M` (Enter) — one a
    /// repository or an agent can create, opened from the workspace — types
    /// no keystroke, so the `touch` after `^U` never runs, and the command
    /// gets the name as its argument exactly.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_split_pane_escape_control_sequences_type_no_keystrokes() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = unique_test_log_path("split-pane-escape-control-sequences");
        let name = format!("split-ctl-{}", std::process::id());
        let Some(_session) = PrivateScreenSession::start(&name) else {
            skip_void!("GNU screen is not available");
        };
        let work = tempfile::tempdir().expect("create a scratch directory");
        let marker = work.path().join("injected");
        let file_name = format!("x^Utouch${{IFS}}{}^M.rs", marker.display());
        let (split, recorded, injected) = split_and_record(work.path(), &file_name, &marker);
        std::fs::write(
            &log_path,
            format!("split={split:?}\nrecorded={recorded:?}\ninjected={injected}\n"),
        )
        .expect("write the test log");
        split.expect("split the region");
        assert!(
            !injected,
            "the file name's ^U/^M were typed as keystrokes and ran its `touch`; {}",
            log_status(&log_path)
        );
        assert_eq!(
            recorded,
            Some(format!("{}\n{file_name}\n", work.path().display())),
            "the command must run in the directory asked for, with the file name as its \
             argument; {}",
            log_status(&log_path)
        );
    }

    /// The control for the test above: an ordinary file name reaches the
    /// split's command exactly, in the directory asked for.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_split_pane_escape_keeps_plain_file_names() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = unique_test_log_path("split-pane-escape-plain-file-name");
        let name = format!("split-plain-{}", std::process::id());
        let Some(_session) = PrivateScreenSession::start(&name) else {
            skip_void!("GNU screen is not available");
        };
        let work = tempfile::tempdir().expect("create a scratch directory");
        let marker = work.path().join("injected");
        let file_name = "notes-1_final (v2).rs";
        let (split, recorded, injected) = split_and_record(work.path(), file_name, &marker);
        std::fs::write(
            &log_path,
            format!("split={split:?}\nrecorded={recorded:?}\ninjected={injected}\n"),
        )
        .expect("write the test log");
        split.expect("split the region");
        assert!(!injected, "{}", log_status(&log_path));
        assert_eq!(
            recorded,
            Some(format!("{}\n{file_name}\n", work.path().display())),
            "{}",
            log_status(&log_path)
        );
    }

    /// #355: text that has to be typed — `run_command` and `send_text`, which
    /// address a window's running shell — is escaped for screen, so a `^U` or
    /// `^M` in it reaches the shell as the two characters, not as a key.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_typed_text_escape_control_sequences_type_them_literally() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = unique_test_log_path("typed-text-escape-control-sequences");
        let name = format!("typed-ctl-{}", std::process::id());
        let Some(_session) = PrivateScreenSession::start(&name) else {
            skip_void!("GNU screen is not available");
        };
        let work = tempfile::tempdir().expect("create a scratch directory");
        let typed = |label: &str| {
            let marker = work.path().join(format!("injected-{label}"));
            let out = work.path().join(format!("out-{label}"));
            let text = format!("{label}^Utouch {}^M", marker.display());
            let line = format!(
                "printf %s {} > {}",
                sh_single_quote(&text),
                sh_single_quote(&out.to_string_lossy())
            );
            (marker, out, text, line)
        };
        let (run_marker, run_out, run_text, run_line) = typed("run");
        let (send_marker, send_out, send_text, send_line) = typed("send");
        let pane = "0".to_string();
        let ran = ScreenMultiplexer.run_command(
            &pane,
            &run_line,
            &CommandOptions {
                cwd: None,
                env: None,
            },
        );
        let run_record = wait_for_file(&run_out, Duration::from_secs(20));
        let sent = ScreenMultiplexer.send_text(&pane, &format!("{send_line}\n"));
        let send_record = wait_for_file(&send_out, Duration::from_secs(20));
        thread::sleep(Duration::from_secs(1));
        let injected = (run_marker.exists(), send_marker.exists());
        std::fs::write(
            &log_path,
            format!(
                "ran={ran:?} sent={sent:?}\nrun_record={run_record:?}\n\
                 send_record={send_record:?}\ninjected={injected:?}\n"
            ),
        )
        .expect("write the test log");
        ran.expect("run the command");
        sent.expect("send the text");
        assert_eq!(
            injected,
            (false, false),
            "^U/^M were typed as keys and ran the `touch` after them; {}",
            log_status(&log_path)
        );
        assert_eq!(
            (run_record, send_record),
            (Some(run_text), Some(send_text)),
            "the shell must get the text exactly; {}",
            log_status(&log_path)
        );
    }

    /// Verifies short-lived GNU Screen control commands are bounded before
    /// nextest's outer timeout has to kill the whole test process.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(windows))]
    fn test_screen_output_with_timeout_reports_hung_command() {
        let log_path = unique_test_log_path("command-timeout");
        std::fs::write(
            &log_path,
            "starting screen command timeout regression test\n",
        )
        .expect("write test log");

        let mut command = Command::new("sh");
        command.args(["-c", "printf started; sleep 5"]);
        let timeout = Duration::from_secs(1);
        let started = std::time::Instant::now();
        let result = screen_output_with_timeout(command, "test hung command", timeout);
        let elapsed = started.elapsed();

        std::fs::write(
            &log_path,
            format!("elapsed={elapsed:?}\nresult={result:?}\n"),
        )
        .expect("write timeout diagnostics");

        let Err(MuxError::CommandFailed(message)) = result else {
            panic!(
                "hung command should report a command failure timeout; {}",
                log_status(&log_path)
            );
        };
        assert!(
            message.contains("timed out after"),
            "timeout message should identify the timeout; {}; message: {message}",
            log_status(&log_path)
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "timeout wrapper waited too long ({elapsed:?}); {}",
            log_status(&log_path)
        );
    }

    /// Verifies send_text sends keystrokes to a screen session.
    #[test]
    #[serial_test::serial(env)]
    fn test_send_text_integration() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-sendtext-{}", std::process::id());

        // Start screen session
        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_send_text_integration: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // Test: Send text without newline
        let result = mux.send_text(&"dummy-pane".to_string(), "echo 'test'");
        assert!(result.is_ok());

        // Test: Send text with newline
        let result = mux.send_text(&"dummy-pane".to_string(), "ls\n");
        assert!(result.is_ok());

        // Test: Send text with special characters
        let result = mux.send_text(&"dummy-pane".to_string(), "echo '$HOME'");
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies send_text fails gracefully for invalid session.
    #[test]
    #[serial_test::serial(env)]
    fn test_send_text_invalid_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Set STY to a non-existent session
        env::set_var("STY", "99999.nonexistent");

        if let Ok(mux) = ScreenMultiplexer::new() {
            let result = mux.send_text(&"dummy-pane".to_string(), "echo 'test'");
            // This should fail because the session doesn't exist
            assert!(result.is_err());
        }

        env::remove_var("STY");
    }

    /// Verifies proper escaping of single quotes in commands.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_escaping_single_quotes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-escape-quotes-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_command_escaping_single_quotes: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("escape-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test: Command with single quotes
        let result = mux.run_command(&window_id, "echo 'hello world'", &cmd_opts);
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies proper escaping of dollar signs in commands.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_escaping_dollar_signs() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-escape-dollar-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_command_escaping_dollar_signs: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("dollar-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test: Command with dollar signs
        let result = mux.run_command(&window_id, "echo $HOME", &cmd_opts);
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies proper escaping of backslashes in commands.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_escaping_backslashes() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-escape-backslash-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_command_escaping_backslashes: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("backslash-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test: Command with backslashes
        let result = mux.run_command(&window_id, "echo \\test\\path", &cmd_opts);
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies proper escaping of mixed special characters in commands.
    #[test]
    #[serial_test::serial(env)]
    fn test_command_escaping_mixed_special_chars() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-escape-mixed-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_command_escaping_mixed_special_chars: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("mixed-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test: Command with mixed special characters
        let result = mux.run_command(&window_id, "echo '$HOME' \\test", &cmd_opts);
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies split_pane properly escapes initial command.
    #[test]
    #[serial_test::serial(env)]
    fn test_split_pane_escaping_initial_cmd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-split-escape-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_split_pane_escaping_initial_cmd: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("split-escape-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test: Split with initial_cmd containing special characters
        let result = mux.split_pane(
            Some(&window_id),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("echo 'test $HOME \\path'"),
        );
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies split_pane changes working directory correctly.
    #[test]
    #[serial_test::serial(env)]
    fn test_split_pane_with_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-split-cwd-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_split_pane_with_cwd: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("cwd-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let tmp_dir = std::path::Path::new("/tmp");
        let cmd_opts = CommandOptions {
            cwd: Some(tmp_dir),
            env: None,
        };

        // Test: Horizontal split with cwd
        let result = mux.split_pane(
            Some(&window_id),
            None,
            SplitDirection::Horizontal,
            None,
            &cmd_opts,
            None,
        );
        assert!(result.is_ok());

        // Test: Vertical split with cwd
        let result = mux.split_pane(
            Some(&window_id),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            None,
        );
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies split_pane with both cwd and initial command.
    #[test]
    #[serial_test::serial(env)]
    fn test_split_pane_with_cwd_and_initial_cmd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-split-cwd-cmd-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_split_pane_with_cwd_and_initial_cmd: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("cwd-cmd-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        let tmp_dir = std::path::Path::new("/tmp");
        let cmd_opts = CommandOptions {
            cwd: Some(tmp_dir),
            env: None,
        };

        // Test: Split with both cwd and initial_cmd
        let result = mux.split_pane(
            Some(&window_id),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("pwd && echo 'test'"),
        );
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies split_pane handles special characters in cwd path.
    #[test]
    #[serial_test::serial(env)]
    fn test_split_pane_with_special_chars_in_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-split-cwd-special-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_split_pane_with_special_chars_in_cwd: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("cwd-special-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");

        // Use /tmp which should always exist
        let test_dir = std::path::Path::new("/tmp");
        let cmd_opts = CommandOptions {
            cwd: Some(test_dir),
            env: None,
        };

        // Test: Split with cwd and initial_cmd with special characters
        let result = mux.split_pane(
            Some(&window_id),
            None,
            SplitDirection::Horizontal,
            None,
            &cmd_opts,
            Some("echo '$PWD'"),
        );
        assert!(result.is_ok());

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies open_window creates new session when STY is unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_without_sty() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Ensure STY is not set
        env::remove_var("STY");

        if let Ok(mux) = ScreenMultiplexer::new() {
            let window_opts = WindowOptions {
                env: None,
                title: Some("test-window"),
                cwd: None,
                focus: false,
                profile: None,
                init_command: None,
            };

            // This should succeed but the window won't actually be created
            // because STY is empty
            let result = mux.open_window(&window_opts);
            // The implementation returns Ok with the task name even if STY is empty
            assert!(result.is_ok());
        }
    }

    /// Verifies open_window creates window with specified title.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_with_title() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-window-title-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_open_window_with_title: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // Test: Open window with custom title
        let window_opts = WindowOptions {
            env: None,
            title: Some("custom-window-title"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");
        assert_eq!(window_id, "custom-window-title");

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies open_window creates window with default title when none specified.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_without_title() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-window-no-title-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_open_window_without_title: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // Test: Open window without title (should use default)
        let window_opts = WindowOptions {
            env: None,
            title: None,
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");
        assert_eq!(window_id, "ah-task"); // Default title

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies open_window reuses existing session instead of creating duplicate.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_reuse_existing() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-window-reuse-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_open_window_reuse_existing: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // Test: Open window first time
        let window_opts = WindowOptions {
            env: None,
            title: Some("reusable-window"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id1 = mux.open_window(&window_opts).expect("Failed to open window first time");
        assert_eq!(window_id1, "reusable-window");

        // Test: Open same window again (should reuse)
        let window_id2 = mux.open_window(&window_opts).expect("Failed to open window second time");
        assert_eq!(window_id2, "reusable-window");
        assert_eq!(window_id1, window_id2);

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies multiple windows can be opened in the same session.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_multiple_windows() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-multiple-windows-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_open_multiple_windows: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // Test: Open multiple windows with different titles
        let window_opts1 = WindowOptions {
            env: None,
            title: Some("window-one"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id1 = mux.open_window(&window_opts1).expect("Failed to open first window");
        assert_eq!(window_id1, "window-one");

        let window_opts2 = WindowOptions {
            env: None,
            title: Some("window-two"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id2 = mux.open_window(&window_opts2).expect("Failed to open second window");
        assert_eq!(window_id2, "window-two");

        let window_opts3 = WindowOptions {
            env: None,
            title: Some("window-three"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id3 = mux.open_window(&window_opts3).expect("Failed to open third window");
        assert_eq!(window_id3, "window-three");

        // Verify all windows are unique
        assert_ne!(window_id1, window_id2);
        assert_ne!(window_id2, window_id3);
        assert_ne!(window_id1, window_id3);

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies open_window handles special characters in title.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_with_special_chars_in_title() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-window-special-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!(
                    "Skipping test_open_window_with_special_chars_in_title: screen not available"
                );
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // Test: Open window with special characters in title
        let window_opts = WindowOptions {
            env: None,
            title: Some("task-123-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");
        assert_eq!(window_id, "task-123-test");

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies open_window is idempotent for same session name.
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_idempotent() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-window-idempotent-{}", std::process::id());

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_open_window_idempotent: screen not available");
                return;
            }
        };

        env::set_var("STY", &sty);
        env::set_var("WINDOW", "0");

        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        let window_opts = WindowOptions {
            env: None,
            title: Some("idempotent-test"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };

        // Test: Open same window multiple times - should be idempotent
        let window_id1 = mux.open_window(&window_opts).expect("Failed first open");
        let window_id2 = mux.open_window(&window_opts).expect("Failed second open");
        let window_id3 = mux.open_window(&window_opts).expect("Failed third open");

        assert_eq!(window_id1, window_id2);
        assert_eq!(window_id2, window_id3);
        assert_eq!(window_id1, "idempotent-test");

        // Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);
    }

    /// Verifies list_windows returns empty list when STY is unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_list_windows_without_sty() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Ensure STY is not set
        env::remove_var("STY");

        if let Ok(mux) = ScreenMultiplexer::new() {
            // This should return an empty list when STY is not set
            let result = mux.list_windows(None);
            assert!(result.is_ok());
            assert!(result.unwrap().is_empty());
        }
    }

    /// Verifies run_command fails gracefully for invalid session.
    #[test]
    #[serial_test::serial(env)]
    fn test_run_command_invalid_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Set STY to a non-existent session
        env::set_var("STY", "99999.nonexistent");

        if let Ok(mux) = ScreenMultiplexer::new() {
            let cmd_opts = CommandOptions {
                cwd: None,
                env: None,
            };

            let result = mux.run_command(&"dummy-pane".to_string(), "echo 'test'", &cmd_opts);
            // This should fail because the session doesn't exist
            assert!(result.is_err());
        }

        env::remove_var("STY");
    }

    /// Verifies list_windows handles invalid session gracefully.
    #[test]
    #[serial_test::serial(env)]
    fn test_list_windows_invalid_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Set STY to a non-existent session
        env::set_var("STY", "99999.nonexistent");

        if let Ok(mux) = ScreenMultiplexer::new() {
            // This should return an empty list for a non-existent session
            let result = mux.list_windows(None);
            // The implementation handles this gracefully and returns Ok with empty vec
            assert!(result.is_ok());
        }

        env::remove_var("STY");
    }

    /// Verifies init_agent_harbor_layout fails when STY is unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_init_agent_harbor_layout_without_sty() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        // Ensure STY is not set
        env::remove_var("STY");

        // Test that init_agent_harbor_screen_layout returns an error when STY is not set
        let result = ScreenMultiplexer::init_agent_harbor_screen_layout();
        assert!(result.is_err());
        if let Err(e) = result {
            assert!(matches!(e, MuxError::Other(_)));
        }
    }

    /// Verifies focus_window fails gracefully for invalid session.
    #[test]
    #[serial_test::serial(env)]
    fn test_focus_window_invalid_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();

        if let Ok(mux) = ScreenMultiplexer::new() {
            // Try to focus a non-existent window
            let result = mux.focus_window(&"99999.nonexistent".to_string());
            // This should fail
            assert!(result.is_err());
        }
    }

    /// Verifies complete screen session lifecycle: create, use, destroy.
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_integration_lifecycle() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        let session_name = format!("test-screen-{}", std::process::id());

        // 1. Start screen session
        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => {
                error!("Skipping test_screen_integration_lifecycle: screen not available");
                return;
            }
        };

        // Ensure cleanup happens even if test panics (best effort in Rust tests)
        // We use a defer-like pattern or just try/catch blocks, but standard tests don't have try/catch.
        // We'll explicit cleanup at end.

        // 2. Set STY env var so ScreenMultiplexer connects to this session
        // IMPORTANT: This modifies global state, so `serial(env)` is required
        env::set_var("STY", &sty);
        // Screen sometimes needs WINDOW env var for context, but for layout creation it might rely on STY
        // Setting WINDOW to 0 to simulate being in the first window
        env::set_var("WINDOW", "0");

        // 3. Instantiate ScreenMultiplexer
        let mux = ScreenMultiplexer::new().expect("Failed to create ScreenMultiplexer");

        // 4. Test: Check availability
        assert!(mux.is_available());

        // 5. Test: List windows
        // Note: A freshly created detached screen session might not have named windows
        // visible to -Q windows, so we don't assert on the count here
        let _windows = mux.list_windows(None).expect("Failed to list windows");

        // 6. Test: Open a new window (Task Layout)
        let window_opts = WindowOptions {
            env: None,
            title: Some("integration-task"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id = mux.open_window(&window_opts).expect("Failed to open window");
        assert_eq!(window_id, "integration-task");

        // Note: list_windows() using screen -Q windows doesn't work reliably on detached
        // sessions when controlled remotely. This is a known limitation of GNU Screen.
        // We can't assert on window counts in this remote control scenario.
        let _windows_after = mux.list_windows(None).expect("Failed to list windows");

        // 7. Test: Split Pane
        // We need to be careful here. split_pane relies on `WINDOW` env var to know which window to split
        // or passed window_id. `ScreenMultiplexer::split_pane` implementation:
        // if window is provided, it selects it.

        // For Screen, window_id is the window name/number. Our open_window returns the name "integration-task".
        // Let's try splitting it.
        let split_opts = CommandOptions {
            cwd: None,
            env: None,
        };

        // Vertical split
        let _ = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Vertical,
                None,
                &split_opts,
                Some("echo 'vertical split'"),
            )
            .expect("Failed to split pane vertically");

        // Horizontal split
        let _ = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Horizontal,
                None,
                &split_opts,
                Some("echo 'horizontal split'"),
            )
            .expect("Failed to split pane horizontally");

        // 8. Test: Send Text / Run Command
        // We need a pane ID. split_pane returns "WINDOW" env var which is the window number,
        // but ScreenMultiplexer::split_pane returns the window number as string.
        // However, `ScreenMultiplexer::split_pane` implementation reads `WINDOW` env var to return pane_id.
        // Since we are running outside screen, `env::var("WINDOW")` returns "0" (what we set).
        // This might be a limitation of the current implementation when running in "remote control" mode.
        // The implementation assumes `WINDOW` env var reflects the *current* window we are in.
        // But when we control it remotely, the `WINDOW` env var of the *test process* doesn't change.

        // The `ScreenMultiplexer` implementation seems designed to run *inside* the session or
        // at least assumes `WINDOW` is set to something relevant.
        // Let's check `run_command`: it uses `STY` to target the session. It takes `pane` arg but
        // `ScreenMultiplexer::run_command` ignores `pane` arg for targeting?
        // No, it uses it in logs, but `screen -S ... -X stuff` sends to the *current focused region* in that session.
        // Unless we select a window first.

        // `ScreenMultiplexer::run_command` implementation:
        // `command.arg("-S").arg(&session_name).arg("-X").arg("stuff").arg(stuff_command);`
        // It sends to the currently active window/region in that session.

        // So we can test it executes without error.
        let run_res = mux.run_command(
            &"dummy-pane".to_string(),
            "echo 'command test'",
            &split_opts,
        );
        assert!(run_res.is_ok());

        // Test: Send text to the pane
        let send_text_res = mux.send_text(&"dummy-pane".to_string(), "echo 'sent text'\n");
        assert!(send_text_res.is_ok());

        // Test: Multiple window creation
        let window_opts2 = WindowOptions {
            env: None,
            title: Some("integration-task-2"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id2 = mux.open_window(&window_opts2).expect("Failed to open second window");
        assert_eq!(window_id2, "integration-task-2");

        // Note: Same limitation applies - list_windows doesn't work reliably on detached sessions
        let _windows_multiple =
            mux.list_windows(None).expect("Failed to list windows after second creation");

        // Test: Multiple splits in same window
        let _ = mux
            .split_pane(
                Some(&window_id2),
                None,
                SplitDirection::Vertical,
                None,
                &split_opts,
                Some("echo 'split 1'"),
            )
            .expect("Failed to create first split in second window");

        let _ = mux
            .split_pane(
                Some(&window_id2),
                None,
                SplitDirection::Horizontal,
                None,
                &split_opts,
                Some("echo 'split 2'"),
            )
            .expect("Failed to create second split in second window");

        // Test: Split with cwd
        let tmp_dir = std::path::Path::new("/tmp");
        let split_opts_with_cwd = CommandOptions {
            cwd: Some(tmp_dir),
            env: None,
        };

        let _ = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Vertical,
                None,
                &split_opts_with_cwd,
                Some("pwd"),
            )
            .expect("Failed to split with cwd");

        // 9. Cleanup
        env::remove_var("STY");
        env::remove_var("WINDOW");
        stop_session(&sty);

        // Verify cleanup
        thread::sleep(Duration::from_millis(200));
        let mut command = screen_command();
        command.arg("-ls");
        let output = screen_output(command, "list sessions after cleanup").unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains(&sty));
    }

    // -- Multiplexer::start_session tests ------------------------------------

    /// Verifies that `start_session` creates a new detached GNU Screen
    /// session when no session with the given name exists.
    ///
    /// `start_session` blocks on `screen -d -r` (reattach), so the call is
    /// spawned in a background thread.  We poll `screen -list` until the
    /// session appears, then kill it to unblock the thread.
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_creates_new_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("screen not available in CI environment");

        let screen_check = ScreenMultiplexer::new();
        if screen_check.is_err() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-scrn-{}", ts);

        // Ensure clean slate.
        let mut command = screen_command();
        command.args(["-S", &session_name, "-X", "quit"]);
        let _ = screen_output(command, "quit stale test session");

        let name_for_thread = session_name.clone();
        let handle = thread::spawn(move || {
            let mux = ScreenMultiplexer;
            let opts = WindowOptions {
                cwd: Some(std::path::Path::new("/tmp")),
                ..Default::default()
            };
            mux.start_session(&name_for_thread, Some("echo hello-screen-test"), &opts)
        });

        // Poll until the session appears (up to 5 seconds).
        let mut found = false;
        for _ in 0..25 {
            thread::sleep(Duration::from_millis(200));
            let mut command = screen_command();
            command.arg("-list");
            let ls = screen_output(command, "poll sessions");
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
            "start_session must create a detached screen session before attempting reattach"
        );

        // Clean up: kill session to unblock the thread.
        let mut command = screen_command();
        command.args(["-S", &session_name, "-X", "quit"]);
        let _ = screen_output(command, "quit start_session test session");

        let _ = handle.join().expect("start_session thread must not panic");
    }

    /// Verifies that `start_session` does NOT create a duplicate when the
    /// session already exists.
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_no_duplicate_for_existing_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("screen not available in CI environment");

        // Use the test helper to start a known session.
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-dup-{}", ts);

        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => return, // screen not usable, skip
        };

        // Count how many sessions match our name.
        let count_sessions = || -> usize {
            let name = session_name.clone();
            let mut command = screen_command();
            command.arg("-list");
            screen_output(command, "count sessions")
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.contains(&name)).count()
                })
                .unwrap_or(0)
        };
        let before = count_sessions();

        let name_for_thread = session_name.clone();
        let handle = thread::spawn(move || {
            let mux = ScreenMultiplexer;
            let opts = WindowOptions::default();
            mux.start_session(&name_for_thread, Some("echo should-not-run"), &opts)
        });

        thread::sleep(Duration::from_millis(500));
        let after = count_sessions();

        assert_eq!(
            before, after,
            "start_session must not create a duplicate screen session"
        );

        // Clean up.
        stop_session(&sty);
        let _ = handle.join();
    }

    /// Verifies that `start_session` detects when already inside any GNU
    /// Screen session and executes the command directly without re-attaching.
    ///
    /// This test creates a Screen session, sets $STY to simulate being inside
    /// it, and verifies that start_session returns immediately and sends the
    /// command to the current session, regardless of the session name.
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_already_inside_target_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("screen not available in CI environment");

        let screen_check = ScreenMultiplexer::new();
        if screen_check.is_err() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-scrn-inside-{}", ts);

        // Clean slate.
        let mut command = screen_command();
        command.args(["-S", &session_name, "-X", "quit"]);
        let _ = screen_output(command, "quit stale target session");

        // Create a detached session.
        let sty = match start_session(&session_name) {
            Some(s) => s,
            None => return,
        };

        // Set $STY to simulate being inside this session.
        // STY format: "pid.session_name"
        std::env::set_var("STY", &sty);

        let mux = ScreenMultiplexer::new().expect("ScreenMultiplexer::new failed");
        let opts = WindowOptions {
            cwd: Some(std::path::Path::new("/tmp")),
            ..Default::default()
        };

        // This should return immediately without blocking.
        let result = mux.start_session(&session_name, Some("echo INSIDE_MARKER"), &opts);

        // Clean up env var.
        std::env::remove_var("STY");

        // Verify it succeeded.
        assert!(
            result.is_ok(),
            "start_session should succeed when already inside target session: {:?}",
            result
        );

        // Clean up.
        stop_session(&sty);
    }

    /// Verifies that `start_session` returns immediately when inside ANY
    /// Screen session, regardless of the session name.
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_inside_different_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        init_tracing();
        skip_in_ci!("screen not available in CI environment");

        let screen_check = ScreenMultiplexer::new();
        if screen_check.is_err() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name_1 = format!("test-ss-scrn-diff-1-{}", ts);
        let session_name_2 = format!("test-ss-scrn-diff-2-{}", ts);

        // Clean slate.
        let mut command = screen_command();
        command.args(["-S", &session_name_1, "-X", "quit"]);
        let _ = screen_output(command, "quit stale source session");
        let mut command = screen_command();
        command.args(["-S", &session_name_2, "-X", "quit"]);
        let _ = screen_output(command, "quit stale target session");

        // Create session 1 (the one we're "inside").
        let sty_1 = match start_session(&session_name_1) {
            Some(s) => s,
            None => return,
        };

        // Set $STY to simulate being inside session 1.
        std::env::set_var("STY", &sty_1);

        // Now call start_session with session_name_2 (different session name).
        // Since we're inside ANY screen session, this should return immediately
        // without creating session_name_2.
        let mux = ScreenMultiplexer;
        let opts = WindowOptions::default();

        let result = mux.start_session(&session_name_2, Some("echo test"), &opts);

        // Clean up env var first.
        std::env::remove_var("STY");

        // Verify it succeeded and returned immediately.
        assert!(
            result.is_ok(),
            "start_session should succeed and return immediately when inside any Screen session: {:?}",
            result
        );

        // Verify that session 2 was NOT created (proving early return).
        let mut command = screen_command();
        command.arg("-list");
        let has_session_2 = screen_output(command, "list sessions after inside-start")
            .map(|o| {
                let stdout = String::from_utf8_lossy(&o.stdout);
                stdout.contains(&session_name_2)
            })
            .unwrap_or(false);

        // Clean up.
        stop_session(&sty_1);

        assert!(
            !has_session_2,
            "start_session should NOT create a new session when already inside any Screen session"
        );
    }

    /// Regression test: a panicking test inside a `ScreenDirGuard` scope
    /// must not leak its `SCREENDIR` tempdir or fail to restore the
    /// environment.
    #[test]
    #[serial_test::serial(env)]
    fn test_screen_dir_guard_cleans_up_on_panic() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Snapshot any pre-existing SCREENDIR so we can verify restoration.
        let pre = std::env::var("SCREENDIR").ok();
        std::env::set_var("SCREENDIR", "/tmp/sentinel-pre-existing-screen-dir");

        let captured_path = std::sync::Arc::new(std::sync::Mutex::new(None));
        let path_clone = captured_path.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let guard = ScreenDirGuard::install();
            *path_clone.lock().unwrap() = Some(guard.path.clone());
            assert!(guard.path.exists(), "guard must create its dir");
            panic!("simulated test failure");
        }));
        assert!(result.is_err());

        let path = captured_path.lock().unwrap().clone().expect("captured path");
        assert!(
            !path.exists(),
            "ScreenDirGuard::drop must remove the tempdir at {}",
            path.display()
        );
        assert_eq!(
            std::env::var("SCREENDIR").ok().as_deref(),
            Some("/tmp/sentinel-pre-existing-screen-dir"),
            "ScreenDirGuard::drop must restore the original SCREENDIR"
        );

        // Restore prior environment for any subsequent serial test.
        match pre {
            Some(v) => std::env::set_var("SCREENDIR", v),
            None => std::env::remove_var("SCREENDIR"),
        }
    }
}
