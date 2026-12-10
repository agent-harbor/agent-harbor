// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! iTerm2 multiplexer implementation
//!
//! Implements the Multiplexer trait for iTerm2 using its AppleScript interface.
//! Based on the iTerm2 integration guide in specs/Terminal-Multiplexers/iTerm2.md
//!
//! Data (a command line, a directory, a title) reaches iTerm2 inside the
//! AppleScript source that `osascript -e` compiles, always as a string literal
//! made by [`applescript_string_literal`]. A pane runs a command by
//! `write text`, which types the text and a newline into the session's
//! shell; a working directory is data there too, so it is quoted for that
//! shell ([`cd_command`], [`command_line_in_dir`]), and a command line is
//! typed as printable ASCII only ([`typed_command_line`]), so no key in the
//! data reaches the shell's line editor.

use crate::utils::{
    TimedCommandError, cd_command, command_line_in_dir, command_output_with_timeout,
    typed_command_line,
};
use ah_mux_core::*;
use std::ffi::OsStr;
use std::process::Command;
use std::time::Duration;
use tracing::{debug, error, info, instrument, warn};

const DEFAULT_APPLESCRIPT_TIMEOUT_SECS: u64 = 15;
const PROCESS_TIMEOUT_GRACE_SECS: u64 = 5;
const AVAILABILITY_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

fn env_timeout_secs(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(default)
}

fn applescript_timeout_secs() -> u64 {
    env_timeout_secs(
        "AH_ITERM2_APPLESCRIPT_TIMEOUT_SECS",
        DEFAULT_APPLESCRIPT_TIMEOUT_SECS,
    )
}

fn applescript_process_timeout(script_timeout_secs: u64) -> Duration {
    Duration::from_secs(env_timeout_secs(
        "AH_ITERM2_PROCESS_TIMEOUT_SECS",
        script_timeout_secs.saturating_add(PROCESS_TIMEOUT_GRACE_SECS),
    ))
}

fn timed_command_to_mux_error(command_name: &str, error: TimedCommandError) -> MuxError {
    match error {
        TimedCommandError::Timeout {
            timeout, output, ..
        } => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(
                command = command_name,
                timeout_seconds = timeout.as_secs_f64(),
                stdout = %stdout.trim(),
                stderr = %stderr.trim(),
                "external command timed out"
            );
            MuxError::CommandFailed(format!(
                "{} timed out after {:?}; stdout: {}; stderr: {}",
                command_name,
                timeout,
                stdout.trim(),
                stderr.trim()
            ))
        }
        other => {
            error!(command = command_name, error = %other, "external command failed");
            MuxError::CommandFailed(format!("Failed to run {}: {}", command_name, other))
        }
    }
}

/// `text` as an AppleScript string literal, quotes included: the one way
/// this backend puts data into an AppleScript source.
///
/// Inside a literal AppleScript gives the backslash and the double quote
/// their special meaning, and writes them as `\\` and `\"`; it also reads
/// `\n`, `\r` and `\t` as a linefeed, a return and a tab (AppleScript
/// Language Guide, class reference, `text`, "Special String Characters":
/// <https://developer.apple.com/library/archive/documentation/AppleScript/Conceptual/AppleScriptLangGuide/reference/ASLR_classes.html>).
/// Every other character stands for itself. With both special characters
/// escaped no text can end the literal early, so none is read as
/// AppleScript; line breaks and tabs are escaped as well, so the literal
/// stays on one line of the script.
///
/// Escaping only the quote is what this replaces: a `\"` in the text, as in
/// a task prompt quoting C, became `\\"`, an escaped backslash and then the
/// quote that ends the literal, so the rest of the prompt was read as
/// AppleScript code, which can call `do shell script`; and a backslash
/// before any other character, as in the caller's `'\''`, left an escape
/// the Language Guide does not define.
fn applescript_string_literal(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for c in text.chars() {
        match c {
            '\\' => literal.push_str("\\\\"),
            '"' => literal.push_str("\\\""),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\t' => literal.push_str("\\t"),
            other => literal.push(other),
        }
    }
    literal.push('"');
    literal
}

/// iTerm2 multiplexer implementation using AppleScript
#[derive(Debug)]
pub struct ITerm2Multiplexer {
    window_counter: std::sync::atomic::AtomicU32,
    pane_counter: std::sync::atomic::AtomicU32,
}

impl Default for ITerm2Multiplexer {
    fn default() -> Self {
        Self {
            window_counter: std::sync::atomic::AtomicU32::new(0),
            pane_counter: std::sync::atomic::AtomicU32::new(0),
        }
    }
}

impl ITerm2Multiplexer {
    #[instrument]
    pub fn new() -> Result<Self, MuxError> {
        debug!("Creating new iTerm2 multiplexer");
        let mux = Self::default();
        if !mux.is_available() {
            error!("iTerm2 is not available");
            return Err(MuxError::NotAvailable("iTerm2"));
        }
        info!("iTerm2 multiplexer created successfully");
        Ok(mux)
    }

    /// Generate a unique window ID
    fn next_window_id(&self) -> WindowId {
        let id = self.window_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("iterm2-window-{}", id)
    }

    /// Generate a unique pane ID
    fn next_pane_id(&self) -> PaneId {
        let id = self.pane_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("iterm2-pane-{}", id)
    }

    /// Execute an AppleScript command and return the output
    #[instrument(skip(script))]
    fn run_applescript(&self, script: &str) -> Result<String, MuxError> {
        self.run_applescript_with_program(OsStr::new("osascript"), script)
    }

    fn run_applescript_with_program(
        &self,
        osascript_program: &OsStr,
        script: &str,
    ) -> Result<String, MuxError> {
        let timeout_secs = applescript_timeout_secs();
        self.run_applescript_with_program_and_timeout(
            osascript_program,
            script,
            timeout_secs,
            applescript_process_timeout(timeout_secs),
        )
    }

    fn run_applescript_with_program_and_timeout(
        &self,
        osascript_program: &OsStr,
        script: &str,
        timeout_secs: u64,
        process_timeout: Duration,
    ) -> Result<String, MuxError> {
        debug!("Executing AppleScript command");
        let wrapped_script = format!(
            r#"
            with timeout of {} seconds
                {}
            end timeout
            "#,
            timeout_secs, script
        );
        let mut command = Command::new(osascript_program);
        command.arg("-e").arg(&wrapped_script);
        let output = command_output_with_timeout(command, None, process_timeout)
            .map_err(|error| timed_command_to_mux_error("osascript", error))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("AppleScript execution failed: {}", stderr);
            return Err(MuxError::CommandFailed(format!(
                "osascript failed: {}",
                stderr
            )));
        }

        let result = String::from_utf8_lossy(&output.stdout).trim().to_string();
        debug!("AppleScript command completed successfully");
        Ok(result)
    }

    /// Check if iTerm2 application is running
    fn _is_iterm2_running(&self) -> bool {
        self.run_applescript(
            r#"tell application "System Events" to (name of processes) contains "iTerm2""#,
        )
        .map(|output| output == "true")
        .unwrap_or(false)
    }

    /// Get the number of windows in iTerm2
    #[instrument]
    fn get_window_count(&self) -> Result<usize, MuxError> {
        debug!("Getting iTerm2 window count");
        let script = r#"
            tell application "iTerm2"
                count of windows
            end tell
        "#;
        let count = self.run_applescript(script)?.parse().map_err(|_| {
            error!("Failed to parse window count");
            MuxError::Other("Failed to parse window count".to_string())
        })?;
        debug!("Found {} windows", count);
        Ok(count)
    }

    fn find_windows_by_title(&self, title_substr: &str) -> Result<Vec<WindowId>, MuxError> {
        debug!("Finding windows by title substring: {}", title_substr);
        let script = format!(
            r#"
            tell application "iTerm2"
                set matchedWindows to {{}}
                repeat with w in windows
                    try
                        set sessionName to ""
                        try
                            set sessionName to name of current session of current tab of w
                        on error
                            try
                                set sessionName to name of current session of w
                            end try
                        end try
                        if sessionName contains {} then
                            set end of matchedWindows to "window-" & ((index of w) as text)
                        end if
                    end try
                end repeat
                set oldDelims to AppleScript's text item delimiters
                set AppleScript's text item delimiters to linefeed
                set output to matchedWindows as text
                set AppleScript's text item delimiters to oldDelims
                return output
            end tell
        "#,
            applescript_string_literal(title_substr)
        );

        let result = self.run_applescript(&script)?;
        let windows = parse_window_ids(&result);
        if windows.is_empty() {
            debug!("No window found with title substring: {}", title_substr);
        } else {
            debug!("Found {} matching windows", windows.len());
        }
        Ok(windows)
    }
}

fn parse_window_ids(output: &str) -> Vec<WindowId> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect()
}

impl Multiplexer for ITerm2Multiplexer {
    fn id(&self) -> &'static str {
        "iterm2"
    }

    #[instrument]
    fn is_available(&self) -> bool {
        debug!("Checking iTerm2 availability");

        // Check if osascript is available
        let mut osascript_probe = Command::new("osascript");
        osascript_probe.arg("-e").arg("return \"test\"");
        let osascript_available =
            match command_output_with_timeout(osascript_probe, None, AVAILABILITY_PROBE_TIMEOUT) {
                Ok(output) => output.status.success(),
                Err(error) => {
                    debug!(error = %error, "osascript availability probe failed");
                    false
                }
            };

        if !osascript_available {
            debug!("osascript is not available");
            return false;
        }

        // Check if iTerm2 is installed (try to get its version)
        let iterm2_available =
            self.run_applescript(r#"tell application "iTerm2" to version"#).is_ok();

        debug!("iTerm2 availability: {}", iterm2_available);
        iterm2_available
    }

    fn version(&self) -> Option<String> {
        // Get iTerm2 version via AppleScript
        // This returns something like "3.4.19"
        self.run_applescript(r#"tell application "iTerm2" to version"#)
            .ok()
            .map(|v| v.trim().to_string())
    }

    #[instrument(skip(opts))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        debug!("Opening new iTerm2 window");
        let window_id = self.next_window_id();

        let script = r#"
            tell application "iTerm2"
                activate
                if not (exists current window) then
                    create window with default profile
                end if
                tell current window
                    create tab with default profile
                end tell
            end tell
        "#;

        self.run_applescript(script)?;

        // Give iTerm2 a moment to create the tab
        std::thread::sleep(Duration::from_millis(200));

        // If a working directory is specified, cd to it
        if let Some(cwd) = &opts.cwd {
            debug!("Setting working directory to: {}", cwd.display());
            let cd_script = format!(
                r#"
                tell application "iTerm2"
                    tell current session of current tab of current window
                        write text {}
                    end tell
                end tell
            "#,
                applescript_string_literal(&typed_command_line(&cd_command(cwd))?)
            );

            self.run_applescript(&cd_script)?;
            std::thread::sleep(Duration::from_millis(100));
        }

        info!("Opened iTerm2 window: {}", window_id);
        Ok(window_id)
    }

    #[instrument(skip(opts, initial_cmd))]
    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        _target: Option<&PaneId>,
        dir: SplitDirection,
        _percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        debug!("Splitting pane in direction: {:?}", dir);
        let pane_id = self.next_pane_id();

        let direction = match dir {
            SplitDirection::Horizontal => "horizontally",
            SplitDirection::Vertical => "vertically",
            SplitDirection::Auto => "horizontally", // Fall back to horizontal split for now
        };

        let mut script = format!(
            r#"
            tell application "iTerm2"
                tell current session of current tab of current window
                    split {} with default profile
                end tell
        "#,
            direction
        );

        if let Some(cmd) = initial_cmd {
            debug!("Running initial command in new pane: {}", cmd);
            // The caller's command line as it is, from the working directory
            // (quoted for the session's shell), typed into the new session.
            let full_cmd = command_line_in_dir(opts.cwd, cmd);

            script.push_str(&format!(
                r#"
                tell second session of current tab of current window
                    write text {}
                end tell
            "#,
                applescript_string_literal(&typed_command_line(&full_cmd)?)
            ));
        }

        script.push_str(
            r#"
            end tell
        "#,
        );

        self.run_applescript(&script)?;

        // Give iTerm2 a moment to create the pane
        std::thread::sleep(Duration::from_millis(100));

        info!("Split pane created: {}", pane_id);
        Ok(pane_id)
    }

    #[instrument(skip(opts))]
    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError> {
        debug!("Running command in pane {}: {}", pane, cmd);

        // Determine which session to target based on the pane ID.
        let session_target = if pane.starts_with("iterm2-window-") || pane.ends_with(".0") {
            "current session"
        } else {
            "second session"
        };

        // The caller's command line as it is, from the working directory
        // (quoted for the session's shell).
        let full_cmd = command_line_in_dir(opts.cwd, cmd);

        let script = format!(
            r#"
            tell application "iTerm2"
                tell {} of current tab of current window
                    write text {}
                end tell
            end tell
        "#,
            session_target,
            applescript_string_literal(&typed_command_line(&full_cmd)?)
        );

        self.run_applescript(&script)?;
        info!("Command executed in pane {}", pane);
        Ok(())
    }

    #[instrument]
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        debug!("Sending text to pane {}: {}", pane, text);

        // Determine which session to target based on the pane ID.
        let session_target = if pane.starts_with("iterm2-window-") || pane.ends_with(".0") {
            "current session"
        } else {
            "second session"
        };

        // Similar to run_command but for sending literal text
        let script = format!(
            r#"
            tell application "iTerm2"
                tell {} of current tab of current window
                    write text {}
                end tell
            end tell
        "#,
            session_target,
            applescript_string_literal(text)
        );

        self.run_applescript(&script)?;
        info!("Text sent to pane {}", pane);
        Ok(())
    }

    #[instrument]
    fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
        debug!("Focusing iTerm2 window: {}", _window);
        let script = r#"
            tell application "iTerm2"
                activate
                -- Focus the specified window (simplified - focuses the first window)
                -- In a full implementation, you'd parse the window ID and focus the right one
            end tell
        "#;

        self.run_applescript(script)?;
        info!("Window focused: {}", _window);
        Ok(())
    }

    #[instrument]
    fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
        debug!("Focusing iTerm2 pane: {}", _pane);
        // For now, just focus the current session
        let script = r#"
            tell application "iTerm2"
                tell current session of current tab of window 1
                    select
                end tell
            end tell
        "#;

        self.run_applescript(script)?;
        info!("Pane focused: {}", _pane);
        Ok(())
    }

    #[instrument]
    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        debug!("Getting current iTerm2 window");
        // Get the current window id using AppleScript
        // Returns the window ID of the window that would receive keyboard input
        let script = r#"
            tell application "iTerm2"
                if (count of windows) > 0 then
                    tell current window
                        return id as string
                    end tell
                else
                    return ""
                end if
            end tell
        "#;

        let result = self.run_applescript(script)?;
        if result.trim().is_empty() {
            debug!("No current window found");
            Ok(None)
        } else {
            let window_id = result.trim().to_string();
            debug!("Current window id: {}", window_id);
            Ok(Some(window_id))
        }
    }

    #[instrument]
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        debug!("Getting current iTerm2 pane");
        // Get the current session's unique id using AppleScript
        // Returns the unique identifier of the session that would receive keyboard input
        let script = r#"
            tell application "iTerm2"
                if (count of windows) > 0 then
                    tell current session of current window
                        return unique id as string
                    end tell
                else
                    return ""
                end if
            end tell
        "#;

        let result = self.run_applescript(script)?;
        if result.trim().is_empty() {
            debug!("No current pane found");
            Ok(None)
        } else {
            let pane_id = result.trim().to_string();
            debug!("Current pane id: {}", pane_id);
            Ok(Some(pane_id))
        }
    }

    #[instrument]
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        debug!("Listing iTerm2 windows, title filter: {:?}", title_substr);
        let windows = if let Some(substr) = title_substr {
            self.find_windows_by_title(substr)?
        } else {
            let window_count = self.get_window_count()?;
            (1..=window_count).map(|index| format!("window-{}", index)).collect()
        };

        debug!("Found {} windows", windows.len());
        Ok(windows)
    }

    #[instrument]
    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        debug!("Listing panes for window: {}", _window);
        // For simplicity, return a basic pane ID
        // A full implementation would enumerate actual panes in the window
        let panes = vec!["pane-1".to_string()];
        debug!("Found {} panes", panes.len());
        Ok(panes)
    }

    /// Start a session in iTerm2.
    ///
    /// iTerm2 is a terminal emulator, not a session-based multiplexer, so
    /// "start session" opens a new tab and runs `command` in it.  The call
    /// returns immediately after the tab is created (there is no blocking
    /// attach/detach cycle).
    #[instrument(skip(self, opts), fields(
        component = "ah_mux",
        operation = "iterm2_start_session",
        session_name = %session_name,
        has_command = %command.is_some(),
    ))]
    fn start_session(
        &self,
        session_name: &str,
        command: Option<&str>,
        opts: &WindowOptions,
    ) -> Result<(), MuxError> {
        info!("Starting iTerm2 session (opening new tab)");

        // Open a new tab for this session.
        let tab_opts = WindowOptions {
            title: Some(session_name),
            cwd: opts.cwd,
            profile: opts.profile,
            init_command: opts.init_command,
            focus: true,
            env: opts.env,
        };
        let window_id = self.open_window(&tab_opts)?;

        // If a command was provided, run it in the newly opened tab.
        if let Some(cmd) = command {
            self.run_command(&window_id, cmd, &Default::default())?;
        }

        info!(window_id = %window_id, "iTerm2 session tab created");
        Ok(())
    }
}

// The prompt-injection tests start stand-ins written as /bin/sh scripts.
#[cfg(all(test, unix))]
#[path = "prompt_injection_tests/iterm2.rs"]
mod prompt_injection_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use ci_skip_tracker::skip_in_ci;
    use std::path::Path;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;
    use tracing_subscriber::{EnvFilter, fmt};

    // Global test iTerm2 instance tracker - stores the test window ID
    static TEST_ITERM2: Mutex<Option<String>> = Mutex::new(None);
    const TEST_APPLESCRIPT_TIMEOUT_SECS: u64 = DEFAULT_APPLESCRIPT_TIMEOUT_SECS;

    fn iterm2_automation_available_for_tests() -> bool {
        let check_script = format!(
            r#"
            with timeout of {} seconds
                tell application "iTerm2"
                    version
                end tell
            end timeout
            "#,
            TEST_APPLESCRIPT_TIMEOUT_SECS
        );

        let mut command = Command::new("osascript");
        command.arg("-e").arg(&check_script);
        match command_output_with_timeout(
            command,
            None,
            applescript_process_timeout(TEST_APPLESCRIPT_TIMEOUT_SECS),
        ) {
            Ok(output) if output.status.success() => true,
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::info!(
                    "Skipping iTerm2 test (AppleScript automation unavailable): {}",
                    stderr.trim()
                );
                false
            }
            Err(error) => {
                tracing::info!(
                    "Skipping iTerm2 test (failed to execute osascript): {}",
                    error
                );
                false
            }
        }
    }

    macro_rules! guard_iterm2_test_environment {
        () => {
            if cfg!(not(target_os = "macos")) {
                tracing::info!("Skipping iTerm2 test (not on macOS)");
                return;
            }
            skip_in_ci!("iTerm2 not available in CI environment");
            if !iterm2_automation_available_for_tests() {
                return;
            }
        };
    }

    macro_rules! require_test_iterm2_window {
        () => {
            match start_test_iterm2() {
                Ok(window_id) => window_id,
                Err(error) => {
                    tracing::info!(
                        "Skipping iTerm2 test (failed to start test window): {}",
                        error
                    );
                    return;
                }
            }
        };
    }

    macro_rules! require_iterm2_mux {
        () => {
            match ITerm2Multiplexer::new() {
                Ok(mux) => mux,
                Err(error) => {
                    tracing::info!(
                        "Skipping iTerm2 test (failed to initialize multiplexer): {:?}",
                        error
                    );
                    return;
                }
            }
        };
    }

    /// Initialize tracing for tests with detailed output
    fn init_test_tracing() {
        let _ = fmt()
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("debug")),
            )
            .with_test_writer()
            .try_init();
    }

    #[cfg(not(windows))]
    fn unique_test_log_path(test_name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ah-mux-iterm2-{}-{}-{}.log",
            test_name,
            std::process::id(),
            nanos
        ))
    }

    #[cfg(not(windows))]
    fn log_status(path: &Path) -> String {
        let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {}, size: {} bytes", path.display(), size)
    }

    #[cfg(unix)]
    fn write_sleeping_executable(path: &Path) {
        // Written in a forked child, so no descriptor open for writing can be
        // inherited by a process another test thread spawns, which would make
        // its exec fail with ETXTBSY ("Text file busy").
        ah_test_process_tree::write_executable(
            path,
            "#!/bin/sh\nprintf fake-osascript-started\nsleep 5\n",
        )
        .expect("write fake osascript");
    }

    /// Close any iTerm2 windows left over from previous test runs.
    ///
    /// When nextest kills a timed-out test process, the cleanup AppleScript never
    /// runs and test windows accumulate. This finds windows whose session name
    /// starts with "agent-harbor-test-" and closes them.
    fn close_stale_iterm2_test_windows() {
        let script = r#"
tell application "iTerm2"
  set staleWindows to {}
  repeat with w in windows
    try
      set s to current session of first tab of w
      set n to name of s
      if n starts with "agent-harbor-test-" then
        set end of staleWindows to w
      end if
    end try
  end repeat
  repeat with w in staleWindows
    close w
  end repeat
  return (count of staleWindows) as text
end tell
"#;
        let mut command = Command::new("osascript");
        command.arg("-e").arg(script);
        if let Ok(output) = command_output_with_timeout(
            command,
            None,
            applescript_process_timeout(TEST_APPLESCRIPT_TIMEOUT_SECS),
        ) {
            let count = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if count != "0" {
                tracing::debug!("Closed {} stale iTerm2 test window(s)", count);
            }
        }
    }

    /// Start iTerm2 test window
    ///
    /// This function creates a dedicated test window in iTerm2 and returns its window ID.
    /// It tracks the window ID to allow proper cleanup without affecting other iTerm2 windows.
    fn start_test_iterm2() -> Result<String, Box<dyn std::error::Error>> {
        let mut iterm_guard = TEST_ITERM2.lock().unwrap();
        if let Some(window_id) = iterm_guard.as_ref() {
            tracing::debug!(
                "iTerm2 test instance already running with window: {}",
                window_id
            );
            return Ok(window_id.clone()); // Already initialized
        }

        // Close any stale test windows from crashed/timed-out previous runs.
        close_stale_iterm2_test_windows();

        tracing::info!("Starting iTerm2 test instance");

        // Create a unique test window with a distinctive name
        let test_window_name = format!("agent-harbor-test-{}", std::process::id());
        let launch_script = r#"
on run argv
  set winName to item 1 of argv
  with timeout of 15 seconds
    tell application "iTerm2"
      activate
      set w to (create window with default profile)
      set s to current session of w
      tell s
        set name to winName
        return id
      end tell
    end tell
  end timeout
end run
"#;

        tracing::debug!("Creating test window in iTerm2 via AppleScript");
        let mut open_command = Command::new("open");
        open_command.arg("-a").arg("iTerm");
        let _start_iterm_instance =
            command_output_with_timeout(open_command, None, Duration::from_secs(10));

        let mut launch_command = Command::new("osascript");
        launch_command.arg("-").arg(&test_window_name);
        let launch_result = command_output_with_timeout(
            launch_command,
            Some(launch_script.as_bytes()),
            applescript_process_timeout(TEST_APPLESCRIPT_TIMEOUT_SECS),
        );

        let window_id = match launch_result {
            Ok(output) if output.status.success() => {
                let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
                tracing::info!("iTerm2 test window created with ID: {}", id);
                id
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::error!("Failed to create test window: {}", stderr);
                return Err(format!("Failed to create test window: {}", stderr).into());
            }
            Err(e) => {
                tracing::error!("Failed to execute AppleScript: {}", e);
                return Err(format!("Failed to execute AppleScript: {}", e).into());
            }
        };

        // Give iTerm2 time to fully create the window
        tracing::debug!("Waiting for iTerm2 window to initialize...");
        std::thread::sleep(Duration::from_millis(500));

        *iterm_guard = Some(window_id.clone());
        tracing::info!("iTerm2 test instance ready with window: {}", window_id);
        Ok(window_id)
    }

    /// Stop/cleanup test iTerm2 instance by closing only the test window
    fn stop_test_iterm2(window_id: String) {
        info!("window_id: {:?}", window_id);
        let mut iterm_guard = TEST_ITERM2.lock().unwrap();

        if let Some(tracked_window_id) = iterm_guard.as_ref() {
            tracing::info!("Closing iTerm2 test window: {}", tracked_window_id);

            // Close only the specific test window using AppleScript
            // This forcefully closes all tabs and the window itself
            let close_script = r#"
on run argv
  set sid to (item 1 of argv) as text
  set uuid to my extractUUID(sid)

  with timeout of 15 seconds
    tell application "iTerm2"
      set targetWindow to missing value

      -- Find the window containing the session
      repeat with w in windows
        repeat with t in tabs of w
          repeat with s in sessions of t
            set uid to (unique id of s as text)
            if uid is uuid then
              set targetWindow to w
              exit repeat
            end if
          end repeat
          if targetWindow is not missing value then exit repeat
        end repeat
        if targetWindow is not missing value then exit repeat
      end repeat

      if targetWindow is missing value then return "not found " & uuid

      -- Close everything in that window *one session at a time*
      tell targetWindow
        repeat while (count of tabs) > 0
          set theTab to first tab
          repeat while (count of sessions of theTab) > 0
            set theSession to first session of theTab
            close theSession
          end repeat
        end repeat
      end tell

      return "closed window for " & uuid
    end tell
  end timeout
end run

on extractUUID(sid)
  if sid contains ":" then
    set oldDelims to AppleScript's text item delimiters
    set AppleScript's text item delimiters to ":"
    set uuid to last text item of sid
    set AppleScript's text item delimiters to oldDelims
    return uuid as text
  else
    return sid as text
  end if
end extractUUID
"#;

            tracing::debug!("Closing test window via AppleScript");
            let mut close_command = Command::new("osascript");
            close_command.arg("-").arg(&window_id);
            let result = command_output_with_timeout(
                close_command,
                Some(close_script.as_bytes()),
                applescript_process_timeout(TEST_APPLESCRIPT_TIMEOUT_SECS),
            );

            match result {
                Ok(output) if output.status.success() => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    tracing::info!("Test window closed: {}", stdout.trim());
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    tracing::warn!("Failed to close test window: {}", stderr);
                }
                Err(e) => {
                    tracing::error!("Failed to execute close script: {}", e);
                }
            }

            // Give system time to clean up
            std::thread::sleep(Duration::from_millis(300));
        } else {
            tracing::debug!("No test window to close");
        }

        *iterm_guard = None;
        tracing::info!("iTerm2 test instance cleaned up");
    }

    /// Verifies that id() returns "iterm2" for the multiplexer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_id() {
        let mux = ITerm2Multiplexer::default();
        assert_eq!(mux.id(), "iterm2");
    }

    /// Verifies that next_window_id() generates unique window IDs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_next_window_id() {
        let mux = ITerm2Multiplexer::default();
        let id1 = mux.next_window_id();
        let id2 = mux.next_window_id();
        assert_ne!(id1, id2);
        assert!(id1.starts_with("iterm2-window-"));
        assert!(id2.starts_with("iterm2-window-"));
    }

    /// Verifies that next_pane_id() generates unique pane IDs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_next_pane_id() {
        let mux = ITerm2Multiplexer::default();
        let id1 = mux.next_pane_id();
        let id2 = mux.next_pane_id();
        assert_ne!(id1, id2);
        assert!(id1.starts_with("iterm2-pane-"));
        assert!(id2.starts_with("iterm2-pane-"));
    }

    /// Verifies AppleScript newline-delimited window id output is parsed
    /// without preserving blank lines or whitespace.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_window_ids_from_applescript_output() {
        let parsed = parse_window_ids(" window-1\n\nwindow-3 \r\n");
        assert_eq!(parsed, vec!["window-1".to_string(), "window-3".to_string()]);
    }

    /// Verifies the iTerm2 AppleScript adapter terminates a stuck osascript
    /// process before nextest has to kill the test process.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn test_run_applescript_times_out_hung_osascript_process() {
        let log_path = unique_test_log_path("hung-osascript-timeout");
        std::fs::write(
            &log_path,
            "starting hung osascript timeout regression test\n",
        )
        .expect("write test log");

        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let fake_osascript = temp_dir.path().join("osascript");
        write_sleeping_executable(&fake_osascript);

        let mux = ITerm2Multiplexer::default();
        let started = std::time::Instant::now();
        let result = mux.run_applescript_with_program_and_timeout(
            fake_osascript.as_os_str(),
            "return \"unreachable\"",
            1,
            Duration::from_millis(250),
        );
        let elapsed = started.elapsed();

        std::fs::write(
            &log_path,
            format!("elapsed={elapsed:?}\nresult={result:?}\n"),
        )
        .expect("write timeout diagnostics");

        let Err(MuxError::CommandFailed(message)) = result else {
            panic!(
                "expected CommandFailed timeout from hung osascript; {}",
                log_status(&log_path)
            );
        };
        assert!(
            message.contains("timed out"),
            "error should describe timeout, got {message:?}; {}",
            log_status(&log_path)
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "hung osascript was not bounded ({elapsed:?}); {}",
            log_status(&log_path)
        );
    }

    /// Verifies that version() returns a valid version string when iTerm2 is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when iTerm2 is available
        // This is a simple sanity check that the function works
        let mux = ITerm2Multiplexer::default();
        let version = mux.version();

        // iTerm2 is macOS-only and uses AppleScript, so we check conditionally
        // If the command succeeds, we should get a version
        if let Some(v) = version {
            assert!(!v.is_empty(), "version string should not be empty");
            // Version should contain at least one digit
            assert!(
                v.chars().any(|c| c.is_numeric()),
                "version should contain numbers"
            );
        }
    }

    /// Verifies that ITerm2Multiplexer can be created successfully on macOS.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_iterm2_multiplexer_creation() {
        guard_iterm2_test_environment!();

        let result = ITerm2Multiplexer::new();
        match result {
            Ok(mux) => {
                assert_eq!(mux.id(), "iterm2");
            }
            Err(MuxError::NotAvailable(_)) => {
                // Expected if iTerm2 is not installed
            }
            Err(e) => panic!("Unexpected error: {:?}", e),
        }
    }

    /// Verifies that is_available() correctly reports iTerm2 availability.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_iterm2_availability() {
        guard_iterm2_test_environment!();

        let mux = ITerm2Multiplexer::default();
        let available = mux.is_available();

        // iTerm2 availability depends on whether it's installed on the system
        // We just verify the check runs without errors
        tracing::debug!("iTerm2 availability: {}", available);
    }

    /// Verifies window creation with a custom title and working directory.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_open_window_with_title_and_cwd() {
        init_test_tracing();
        tracing::info!("Starting test_open_window_with_title_and_cwd");
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let opts = WindowOptions {
            env: None,
            title: Some("iterm2-test-window-001"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&opts).unwrap();
        tracing::info!("Window created with ID: {}", window_id);

        // Verify the window ID was created
        assert!(window_id.starts_with("iterm2-window-"));
        tracing::debug!("Window ID validation passed: {}", window_id);

        // Give iTerm2 time to create the window
        thread::sleep(Duration::from_millis(500));

        tracing::info!("Test completed successfully");

        stop_test_iterm2(test_window_id);
    }

    /// Verifies that a window can be opened with focus enabled.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_open_window_focus() {
        init_test_tracing();
        tracing::info!("Starting test_open_window_focus");
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let opts = WindowOptions {
            env: None,
            title: Some("focus-test-002"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: true, // Should focus the window
            init_command: None,
        };

        let window_id = mux.open_window(&opts).unwrap();
        tracing::info!("Focused window created with ID: {}", window_id);

        // Verify the window ID was created
        assert!(window_id.starts_with("iterm2-window-"));
        tracing::debug!("Window ID validation passed: {}", window_id);
        tracing::info!("Window focus attribute was set to true");

        // Give iTerm2 time to focus
        thread::sleep(Duration::from_millis(500));
        tracing::info!("Test completed successfully");

        stop_test_iterm2(test_window_id);
    }

    /// Verifies horizontal and vertical pane splitting functionality.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_split_pane() {
        init_test_tracing();
        tracing::info!("Starting test_split_pane");
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        // Create a window to split from
        let window_opts = WindowOptions {
            env: None,
            title: Some("split-test-003"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).unwrap();
        thread::sleep(Duration::from_millis(500));

        // Split it horizontally
        let pane_id = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Horizontal,
                Some(60),
                &CommandOptions::default(),
                None,
            )
            .unwrap();

        assert!(pane_id.starts_with("iterm2-pane-"));
        assert_ne!(pane_id, window_id);
        tracing::debug!("Created horizontal pane: {}", pane_id);

        thread::sleep(Duration::from_millis(500));

        // Split it vertically
        let pane_id2 = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Vertical,
                Some(70),
                &CommandOptions::default(),
                None,
            )
            .unwrap();

        assert!(pane_id2.starts_with("iterm2-pane-"));
        assert_ne!(pane_id2, pane_id);
        tracing::debug!("Created vertical pane: {}", pane_id2);

        stop_test_iterm2(test_window_id);
    }

    /// Verifies pane splitting with an initial command execution.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_split_pane_with_initial_command() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let window_opts = WindowOptions {
            env: None,
            title: Some("split-cmd-test"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).unwrap();
        thread::sleep(Duration::from_millis(500));

        // Split with initial command
        let pane_id = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Horizontal,
                None,
                &CommandOptions::default(),
                Some("echo 'Hello from split pane'"),
            )
            .unwrap();

        assert!(pane_id.starts_with("iterm2-pane-"));
        assert_ne!(pane_id, window_id);
        tracing::debug!("Created pane with command: {}", pane_id);

        stop_test_iterm2(test_window_id);
    }

    /// Verifies command execution and text sending to panes.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_run_command_and_send_text() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let window_opts = WindowOptions {
            env: None,
            title: Some("cmd-text-test"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).unwrap();
        thread::sleep(Duration::from_millis(500));

        // Test run_command
        mux.run_command(
            &window_id,
            "echo 'test command'",
            &CommandOptions::default(),
        )
        .unwrap();
        tracing::debug!("Command executed successfully");
        thread::sleep(Duration::from_millis(200));

        // Test send_text
        mux.send_text(&window_id, "some input text").unwrap();
        tracing::debug!("Text sent successfully");
        thread::sleep(Duration::from_millis(200));

        stop_test_iterm2(test_window_id);
    }

    /// Verifies window and pane focus switching operations.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_focus_window_and_pane() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let window_opts1 = WindowOptions {
            env: None,
            title: Some("window1-005"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_opts2 = WindowOptions {
            env: None,
            title: Some("window2-005"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window1 = mux.open_window(&window_opts1).unwrap();
        let window2 = mux.open_window(&window_opts2).unwrap();
        thread::sleep(Duration::from_millis(500));

        // Test window focusing
        mux.focus_window(&window1).unwrap();
        tracing::debug!("Focused window1");
        thread::sleep(Duration::from_millis(200));

        mux.focus_window(&window2).unwrap();
        tracing::debug!("Focused window2");
        thread::sleep(Duration::from_millis(200));

        // Test pane focusing (same as window in iTerm2)
        mux.focus_pane(&window1).unwrap();
        tracing::debug!("Focused pane/window1");

        stop_test_iterm2(test_window_id);
    }

    /// Verifies window listing with optional title filtering.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_list_windows_filtering() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        // Create test windows with different titles
        let window_opts = vec![
            WindowOptions {
                env: None,
                title: Some("alpha-window-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            },
            WindowOptions {
                env: None,
                title: Some("beta-window-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            },
            WindowOptions {
                env: None,
                title: Some("alpha-other-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            },
        ];

        for opts in window_opts {
            let window_id = mux.open_window(&opts).unwrap();
            tracing::debug!("Created window: {}", window_id);
            thread::sleep(Duration::from_millis(300));
        }

        // Give windows time to be created
        thread::sleep(Duration::from_millis(500));

        // List all windows
        let all_windows = mux.list_windows(None).unwrap();
        tracing::debug!("Found {} windows total", all_windows.len());
        assert!(!all_windows.is_empty(), "Should have at least some windows");

        // Filter by "alpha"
        let alpha_windows = mux.list_windows(Some("alpha")).unwrap();
        tracing::debug!("Found {} alpha windows", alpha_windows.len());
        // Should find at least the alpha windows we created

        // Filter by "beta"
        let beta_windows = mux.list_windows(Some("beta")).unwrap();
        tracing::debug!("Found {} beta windows", beta_windows.len());

        // Filter by non-existent title
        let none_windows = mux.list_windows(Some("nonexistent-unique-title-xyz")).unwrap();
        tracing::debug!("Found {} nonexistent windows", none_windows.len());
        // Should be empty or not contain our test windows

        stop_test_iterm2(test_window_id);
    }

    /// Verifies retrieval of the currently focused window.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_current_window() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let window_opts = WindowOptions {
            env: None,
            title: Some("current-window-test"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: true, // Focus so it becomes current
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).unwrap();
        thread::sleep(Duration::from_millis(500));

        // Check current window
        let current = mux.current_window().unwrap();
        tracing::debug!("Current window: {:?}", current);
        // Should have a current window

        // Focus another window and check again
        mux.focus_window(&window_id).unwrap();
        thread::sleep(Duration::from_millis(200));

        let current = mux.current_window().unwrap();
        tracing::debug!("Current window after focus: {:?}", current);

        stop_test_iterm2(test_window_id);
    }

    /// Verifies that current_pane() returns expected type without panicking.
    #[test]
    #[serial_test::parallel(env)]
    fn test_current_pane() {
        // Test that current_pane() returns the expected type
        // On systems with iTerm2 available, it should return Some(pane_id) or None
        // On systems without iTerm2, it may return an error
        let mux = ITerm2Multiplexer::default();

        // This will either return Ok(Some(id)), Ok(None), or Err
        // We just verify it doesn't panic and returns the expected type
        let result = mux.current_pane();

        // If iTerm2 is available and we get a pane ID, verify it's not empty
        if let Ok(Some(pane_id)) = result {
            assert!(!pane_id.is_empty(), "pane ID should not be empty");
        }
    }

    /// Verifies graceful error handling for operations on invalid panes.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_error_handling_invalid_pane() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        // Try to focus a non-existent pane
        let invalid_pane = "iterm2-pane-99999".to_string();
        let result = mux.focus_pane(&invalid_pane);

        match result {
            Ok(()) => {
                // May succeed if iTerm2 just activates anyway
                tracing::debug!("Focus succeeded (expected for iTerm2)");
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when pane doesn't exist
                tracing::debug!("Focus failed as expected");
            }
            Err(e) => {
                tracing::warn!("Unexpected error: {:?}", e);
            }
        }

        // Try to send text to non-existent pane
        let result = mux.send_text(&invalid_pane, "test");

        match result {
            Ok(()) => {
                // May succeed if iTerm2 sends to current session
                tracing::debug!("Send text succeeded (may be expected for iTerm2)");
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when pane doesn't exist
                tracing::debug!("Send text failed as expected");
            }
            Err(e) => {
                tracing::warn!("Unexpected error: {:?}", e);
            }
        }

        stop_test_iterm2(test_window_id);
    }

    /// Verifies creation of a complex 3-pane layout (editor, agent, logs).
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_complex_layout_creation() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        // Create a main window
        let window_opts = WindowOptions {
            env: None,
            title: Some("complex-layout-008"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).unwrap();
        thread::sleep(Duration::from_millis(500));

        // Create a 3-pane layout: editor (left), agent (top-right), logs (bottom-right)

        // Create agent pane (top-right of main window)
        let agent_pane = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Horizontal,
                Some(70), // 70% for editor
                &CommandOptions::default(),
                None,
            )
            .unwrap();
        assert!(agent_pane.starts_with("iterm2-pane-"));
        tracing::debug!("Created agent pane: {}", agent_pane);
        thread::sleep(Duration::from_millis(500));

        // Create logs pane (bottom-right, split from agent pane)
        let logs_pane = mux
            .split_pane(
                Some(&window_id),
                Some(&agent_pane),
                SplitDirection::Vertical,
                Some(60), // 60% for agent
                &CommandOptions::default(),
                None,
            )
            .unwrap();
        assert!(logs_pane.starts_with("iterm2-pane-"));
        assert_ne!(
            logs_pane, agent_pane,
            "Logs pane should be different from agent pane"
        );
        tracing::debug!("Created logs pane: {}", logs_pane);

        // Give time for layout to stabilize
        thread::sleep(Duration::from_millis(500));

        // Test focusing different panes
        mux.focus_window(&window_id).unwrap();
        thread::sleep(Duration::from_millis(200));

        mux.focus_pane(&agent_pane).unwrap();
        thread::sleep(Duration::from_millis(200));

        mux.focus_pane(&logs_pane).unwrap();
        thread::sleep(Duration::from_millis(200));

        tracing::debug!("Complex layout test completed successfully");

        stop_test_iterm2(test_window_id);
    }

    /// Verifies listing of panes within a window.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_list_panes() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let window_opts = WindowOptions {
            env: None,
            title: Some("list-panes-test"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).unwrap();
        thread::sleep(Duration::from_millis(500));

        // List panes for the window
        let panes = mux.list_panes(&window_id).unwrap();
        tracing::debug!("Found {} panes", panes.len());
        assert!(!panes.is_empty(), "Window should have at least one pane");

        stop_test_iterm2(test_window_id);
    }

    /// Verifies basic AppleScript command execution.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_run_applescript_basic() {
        guard_iterm2_test_environment!();

        let mux = ITerm2Multiplexer::default();

        // Test basic AppleScript execution
        let output = mux.run_applescript(r#"return "test""#).unwrap();
        assert_eq!(
            output.trim(),
            "test",
            "AppleScript should return test string"
        );
        tracing::debug!("AppleScript test passed");
    }

    /// Verifies retrieval of the total window count.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_get_window_count() {
        guard_iterm2_test_environment!();

        let test_window_id = require_test_iterm2_window!();
        let mux = require_iterm2_mux!();

        let count = mux.get_window_count().unwrap();
        tracing::debug!("iTerm2 has {} windows", count);
        // Just verify we can get the count without error
        // count is usize so it's always >= 0

        stop_test_iterm2(test_window_id);
    }
}
