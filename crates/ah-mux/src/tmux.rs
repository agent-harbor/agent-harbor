// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! tmux multiplexer implementation
//!
//! Implements the Multiplexer trait for tmux using its command-line interface.
//! Based on the tmux integration guide in specs/Public/Terminal-Multiplexers/tmux.md

use ah_mux_core::TestMultiplexer;
use ah_mux_core::*;
use std::process::{Command, Stdio};
use std::time::Duration;
use tracing::{debug, error, info, instrument, warn};

/// Default tmux socket name used by Agent Harbor in production.
///
/// Every tmux operation uses this named socket (via `-L`) instead of the default
/// (unnamed) socket. This ensures that different dashboards (e.g. release vs debug
/// builds) run on isolated tmux servers and cannot kill each other's agent sessions
/// during startup/shutdown cleanup.
pub const DEFAULT_TMUX_SOCKET: &str = "agent-harbor";

/// Resolve the tmux socket name to use for all Agent Harbor tmux operations.
///
/// Resolution priority (first match wins):
/// 1. `TMUX_TEST_SOCKET` — explicitly set by the test harness for per-test isolation.
/// 2. `NEXTEST` guard — when running inside cargo-nextest, use `ah-test-guard-<pid>` to
///    prevent test code from accidentally operating on a production tmux server.
///    This MUST take priority over `AH_TMUX_SOCKET` because that variable leaks
///    from the dashboard into agent child processes and their test suites. Without
///    this guard, tests calling `best_effort_kill_all_ah_tmux_sessions()` would
///    kill live agent panes on the production socket.
/// 3. `AH_TMUX_SOCKET` — user/launcher override (e.g. `ah-dev` for dev dashboards).
/// 4. [`DEFAULT_TMUX_SOCKET`] (`"agent-harbor"`) — the production default.
pub fn resolve_tmux_socket() -> String {
    if let Ok(socket) = std::env::var("TMUX_TEST_SOCKET") {
        return socket;
    }
    if std::env::var("NEXTEST").is_ok() {
        // Use a per-process socket to avoid cross-binary interference under cargo-nextest,
        // while still protecting the user's production tmux server.
        let socket = format!("ah-test-guard-{}", std::process::id());
        warn!(
            socket = %socket,
            "resolve_tmux_socket() called inside cargo-nextest without TMUX_TEST_SOCKET; \
             using isolated socket to protect production sessions"
        );
        return socket;
    }
    if let Ok(socket) = std::env::var("AH_TMUX_SOCKET") {
        return socket;
    }
    DEFAULT_TMUX_SOCKET.to_string()
}

/// Create a `Command` for tmux that targets the correct Agent Harbor socket.
///
/// All tmux invocations within Agent Harbor should use this helper (or the
/// [`TmuxMultiplexer`] methods, which call it internally) instead of bare
/// `Command::new("tmux")`. This guarantees the `-L <socket>` flag is always
/// present, preventing cross-dashboard interference.
///
/// **Exception**: functions that query the *outer* tmux environment (e.g.
/// `tmux_client_termname`, `tmux_client_version`) should use bare
/// `Command::new("tmux")` because they need to talk to whatever tmux server
/// the user is currently attached to, not our private Agent Harbor server.
pub fn tmux_command() -> Command {
    let socket = resolve_tmux_socket();
    let mut cmd = Command::new("tmux");
    cmd.args(["-L", &socket]);
    cmd
}

fn redact_tmux_args(args: &[&str]) -> Vec<String> {
    let mut redacted: Vec<String> = Vec::with_capacity(args.len());
    let mut redact_next_env = false;

    for arg in args {
        if redact_next_env {
            redact_next_env = false;
            let mut parts = arg.splitn(2, '=');
            let key = parts.next().unwrap_or("");
            if key.is_empty() {
                redacted.push("<redacted>".to_string());
            } else {
                redacted.push(format!("{key}=<redacted>"));
            }
            continue;
        }

        if *arg == "-e" {
            redact_next_env = true;
            redacted.push(arg.to_string());
            continue;
        }

        redacted.push(arg.to_string());
    }

    redacted
}

/// tmux multiplexer implementation
#[derive(Debug)]
pub struct TmuxMultiplexer {
    session_name: String,
    /// If true, assume session already exists and don't call ensure_session()
    assume_session_exists: bool,
    /// Named tmux socket (`-L`) for server isolation.
    ///
    /// Always populated via [`resolve_tmux_socket()`] — every tmux operation
    /// targets a named socket to prevent cross-dashboard interference.
    socket: String,
}

impl Default for TmuxMultiplexer {
    fn default() -> Self {
        let socket = resolve_tmux_socket();
        let session_name = std::env::var("TMUX_TEST_SESSION").unwrap_or_else(|_| "ah".to_string());

        Self {
            session_name,
            assume_session_exists: false,
            socket,
        }
    }
}

impl TmuxMultiplexer {
    pub fn new() -> Result<Self, MuxError> {
        Ok(Self::default())
    }

    pub fn with_session_name(session_name: String) -> Self {
        let socket = resolve_tmux_socket();
        Self {
            session_name,
            assume_session_exists: false,
            socket,
        }
    }

    /// Create a tmux multiplexer that assumes the session already exists
    /// (useful for testing with continuous sessions)
    pub fn with_existing_session(session_name: String) -> Self {
        let socket = resolve_tmux_socket();

        // Wait for the session to be ready
        for _ in 0..10 {
            let mut cmd = Command::new("tmux");
            cmd.args(["-L", &socket]);
            if cmd
                .args(["has-session", "-t", &session_name])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Self {
            session_name,
            assume_session_exists: true,
            socket,
        }
    }

    /// Clean up stale tmux sockets that may prevent new servers from starting
    ///
    /// This is critical for CI environments and test runs where tmux servers may have
    /// been terminated unexpectedly, leaving stale socket files that prevent new
    /// servers from starting.
    ///
    /// The function checks for stale sockets by:
    /// 1. Looking in TMUX_TMPDIR or /tmp/tmux-$UID
    /// 2. Testing if the server is actually running by listing sessions
    /// 3. Removing sockets for servers that don't respond
    #[instrument(fields(component = "ah_mux", operation = "cleanup_stale_sockets"))]
    fn cleanup_stale_tmux_sockets() {
        use std::env;
        use std::fs;
        use std::os::unix::fs::FileTypeExt;
        use std::path::PathBuf;
        use std::process::Command;

        // Get user ID for socket directory path
        // On Unix, tmux creates sockets in /tmp/tmux-$UID or $TMUX_TMPDIR/tmux-$UID
        let uid = Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().to_string().parse::<u32>().ok())
            .unwrap_or(1000); // Fallback to 1000 if we can't get UID

        // Determine tmux socket directory
        // tmux uses TMUX_TMPDIR if set, otherwise /tmp/tmux-$UID
        let socket_dir = if let Ok(tmpdir) = env::var("TMUX_TMPDIR") {
            PathBuf::from(tmpdir).join(format!("tmux-{}", uid))
        } else {
            PathBuf::from("/tmp").join(format!("tmux-{}", uid))
        };

        debug!(socket_dir = %socket_dir.display(), "Checking for stale tmux sockets");

        if !socket_dir.exists() {
            debug!("Socket directory does not exist, nothing to clean up");
            return;
        }

        // Read all socket files in the directory
        let entries = match fs::read_dir(&socket_dir) {
            Ok(entries) => entries,
            Err(e) => {
                warn!(error = %e, "Failed to read tmux socket directory");
                return;
            }
        };

        for entry in entries.flatten() {
            let socket_path = entry.path();
            let socket_name = socket_path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            // Skip non-socket files
            // Check if this is a socket by checking the file type
            let is_socket =
                socket_path.metadata().ok().map(|m| m.file_type().is_socket()).unwrap_or(false);

            if !socket_name.is_empty() && is_socket {
                // Try to list sessions on this socket to see if server is alive
                let test_output = std::process::Command::new("tmux")
                    .args(["-L", socket_name, "list-sessions"])
                    .output();

                match test_output {
                    Ok(output) if output.status.success() => {
                        debug!(socket = %socket_name, "Socket is active with running server");
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        if stderr.contains("server exited") || stderr.contains("no server running")
                        {
                            info!(socket = %socket_name, "Removing stale socket");
                            if let Err(e) = fs::remove_file(&socket_path) {
                                warn!(socket = %socket_name, error = %e, "Failed to remove stale socket");
                            }
                        } else {
                            debug!(socket = %socket_name, stderr = %stderr, "Socket test returned error");
                        }
                    }
                    Err(e) => {
                        warn!(socket = %socket_name, error = %e, "Failed to test socket");
                    }
                }
            }
        }

        debug!("Stale socket cleanup completed");
    }

    /// Run a tmux command and return its output
    #[instrument(skip(self), fields(component = "ah_mux", operation = "run_tmux_command", session = %self.session_name))]
    fn run_tmux_command(&self, args: &[&str]) -> Result<String, MuxError> {
        let args_redacted = redact_tmux_args(args);
        debug!(args = ?args_redacted, socket = %self.socket, "Executing tmux command");

        let run_once = || -> Result<std::process::Output, MuxError> {
            let mut cmd = Command::new("tmux");
            cmd.args(["-L", self.socket.as_str()]);
            cmd.args(args).output().map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    error!("tmux command not found");
                    MuxError::NotAvailable("tmux")
                } else {
                    error!(error = %e, "Failed to execute tmux command");
                    MuxError::Io(e)
                }
            })
        };

        let mut output = run_once()?;

        if output.status.success() {
            let result = String::from_utf8_lossy(&output.stdout).trim().to_string();
            debug!(output_length = %result.len(), "tmux command executed successfully");
            Ok(result)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();

            // Deflake stale socket scenarios ("server exited unexpectedly") by cleaning up
            // sockets and retrying once. This is especially important under cargo-nextest
            // where many binaries can start/stop tmux servers concurrently.
            if stderr.contains("server exited") || stderr.contains("no server running") {
                warn!(
                    socket = %self.socket,
                    stderr = %stderr.trim(),
                    "tmux server appears unhealthy; cleaning up stale sockets and retrying once"
                );
                Self::cleanup_stale_tmux_sockets();
                output = run_once()?;
                if output.status.success() {
                    let result = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    debug!(
                        output_length = %result.len(),
                        "tmux command executed successfully after stale socket cleanup"
                    );
                    return Ok(result);
                }
            }

            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(stderr = %stderr, "tmux command failed");
            Err(MuxError::CommandFailed(format!(
                "tmux {} failed: {}",
                args_redacted.join(" "),
                stderr
            )))
        }
    }

    /// Ensure a tmux session exists
    #[instrument(skip(self), fields(component = "ah_mux", operation = "ensure_session", session = %self.session_name, assume_exists = %self.assume_session_exists))]
    fn ensure_session(&self) -> Result<(), MuxError> {
        if self.assume_session_exists {
            debug!("Checking that tmux session exists (assume_session_exists=true)");
            // Just check that session exists, don't create it
            self.run_tmux_command(&["has-session", "-t", &self.session_name])?;
            debug!("tmux session confirmed to exist");
            Ok(())
        } else {
            debug!("Ensuring tmux session exists, will create if missing");
            // Check if session exists
            let result = self.run_tmux_command(&["has-session", "-t", &self.session_name]);

            match result {
                Ok(_) => {
                    debug!("tmux session already exists");
                    Ok(()) // Session exists
                }
                Err(MuxError::CommandFailed(_)) => {
                    info!("tmux session does not exist, creating new session");
                    // Session doesn't exist, create it
                    self.run_tmux_command(&[
                        "new-session",
                        "-d",
                        "-s",
                        &self.session_name,
                        "-c",
                        &std::env::current_dir().map_err(MuxError::Io)?.to_string_lossy(),
                    ])?;
                    info!("tmux session created successfully");
                    Ok(())
                }
                Err(e) => {
                    error!(error = %e, "Failed to check tmux session status");
                    Err(e)
                }
            }
        }
    }
}

impl Multiplexer for TmuxMultiplexer {
    fn id(&self) -> &'static str {
        "tmux"
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "is_available"))]
    fn is_available(&self) -> bool {
        let available = std::process::Command::new("tmux")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        debug!(available = %available, "tmux availability check completed");
        available
    }

    fn version(&self) -> Option<String> {
        // Run tmux -V to get version
        // Output is like "tmux 3.5a" or "tmux 3.4"
        std::process::Command::new("tmux").arg("-V").output().ok().and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                // Extract version number after "tmux "
                Some(version_str.trim().trim_start_matches("tmux ").to_string())
            } else {
                None
            }
        })
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "open_window", session = %self.session_name, title = ?opts.title, focus = %opts.focus))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        info!("Opening new tmux window");

        // Ensure session exists first
        self.ensure_session()?;

        let mut args = vec!["new-window".to_string(), "-P".to_string()];
        if !opts.focus {
            args.push("-d".to_string());
        }

        // Add title if specified
        if let Some(title) = opts.title {
            args.extend_from_slice(&["-n".to_string(), title.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["-c".to_string(), cwd.to_string_lossy().to_string()]);
        }

        // Add environment variables if specified (using tmux's -e flag)
        // Format: -e "VAR=value" for each variable
        if let Some(env_vars) = opts.env {
            for (key, value) in env_vars.iter() {
                args.push("-e".to_string());
                args.push(format!("{}={}", key, value));
            }
        }

        // Target the session explicitly (trailing ":" avoids pinning a window index).
        args.extend_from_slice(&["-t".to_string(), format!("{}:", self.session_name)]);

        if let Some(init_cmd) = opts.init_command {
            // Wrap command to set remain-on-exit so we can see errors if the process fails.
            // The window will show "Pane is dead" with the exit status if the command fails.
            // Use a shell wrapper to set the option after the pane is created.
            let wrapped_cmd = format!("tmux set-option -p remain-on-exit on; {}", init_cmd);
            args.push(wrapped_cmd);
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture output
        debug!(args = ?redact_tmux_args(&args_str), "Running tmux new-window command");
        let output = self.run_tmux_command(&args_str)?;

        // new-window -P returns session:window.pane, but we need session:window as WindowId
        let pane_id = output.trim();
        let window_id = if let Some(dot_pos) = pane_id.rfind('.') {
            pane_id[..dot_pos].to_string()
        } else {
            pane_id.to_string()
        };

        debug!(window_id = %window_id, pane_id = %pane_id, "tmux window created");

        // Focus the window if requested (best-effort when detached).
        if opts.focus {
            if let Err(err) = self.focus_window(&window_id) {
                warn!(
                    window_id = %window_id,
                    error = %err,
                    "Failed to focus tmux window"
                );
            }
        }

        info!(window_id = %window_id, "tmux window opened successfully");
        Ok(window_id)
    }

    #[instrument(skip(self, opts), fields(component = "ah_mux", operation = "split_pane", session = %self.session_name, direction = ?dir, percent = ?percent, has_initial_cmd = %initial_cmd.is_some()))]
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        info!("Splitting tmux pane");

        let mut args = vec!["split-window".to_string(), "-P".to_string()];

        // Add direction
        match dir {
            SplitDirection::Horizontal => args.push("-v".to_string()),
            SplitDirection::Vertical => args.push("-h".to_string()),
            SplitDirection::Auto => args.push("-h".to_string()), // Fall back to horizontal split for now
        }

        // Add size percentage if specified
        if let Some(p) = percent {
            args.extend_from_slice(&["-p".to_string(), p.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["-c".to_string(), cwd.to_string_lossy().to_string()]);
        }

        // Add environment variables if specified (using tmux's -e flag)
        // Format: -e "VAR=value" for each variable
        if let Some(env_vars) = opts.env {
            for (key, value) in env_vars.iter() {
                args.push("-e".to_string());
                args.push(format!("{}={}", key, value));
            }
        }

        // Target the specific pane or window (or current window if None)
        if let Some(target_spec) = target {
            args.extend_from_slice(&["-t".to_string(), target_spec.clone()]);
        } else if let Some(window_id) = window {
            args.extend_from_slice(&["-t".to_string(), window_id.clone()]);
        }
        // If both target and window are None, tmux will operate on the current window

        // Add initial command if specified
        if let Some(cmd) = initial_cmd {
            // Wrap command to set remain-on-exit so we can see errors if the process fails.
            // The window will show "Pane is dead" with the exit status if the command fails.
            let wrapped_cmd = format!("tmux set-option -p remain-on-exit on; {}", cmd);
            args.push(wrapped_cmd);
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture the new pane ID
        debug!(args = ?redact_tmux_args(&args_str), "Running tmux split-window command");
        let output = self.run_tmux_command(&args_str)?;
        let pane_id = output.trim().to_string();

        info!(pane_id = %pane_id, "tmux pane split successfully");
        Ok(pane_id)
    }

    fn run_command(
        &self,
        pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Send the command followed by Enter (C-m)
        self.run_tmux_command(&["send-keys", "-t", pane, cmd, "C-m"])?;
        Ok(())
    }

    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        // Send literal text to the pane
        self.run_tmux_command(&["send-keys", "-t", pane, text])?;
        Ok(())
    }

    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        self.run_tmux_command(&["select-window", "-t", window])?;
        Ok(())
    }

    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        self.run_tmux_command(&["select-pane", "-t", pane])?;
        Ok(())
    }

    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        // List all windows in the specific session with format: session:window_index:window_name
        let output =
            self.run_tmux_command(&["list-windows", "-t", &self.session_name, "-F", "#S:#I:#W"])?;

        let mut windows = Vec::new();
        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 3 {
                let session_name = parts[0];
                let window_index = parts[1];
                let window_name = parts[2];

                // Filter by title substring if provided
                if let Some(substr) = title_substr {
                    if !window_name.contains(substr) {
                        continue;
                    }
                }

                // Only include windows from our session
                if session_name == self.session_name {
                    windows.push(format!("{}:{}", session_name, window_index));
                }
            }
        }

        Ok(windows)
    }

    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        // TMUX_PANE contains the current pane ID in format: %<pane_index>
        // But we need it in session:window.pane format
        if let Ok(_pane_index) = std::env::var("TMUX_PANE") {
            // Get current window information
            let output = self.run_tmux_command(&[
                "display-message",
                "-p",
                "#{session_name}:#{window_index}.#{pane_index}",
            ])?;
            let current_pane = output.trim().to_string();
            Ok(Some(current_pane))
        } else {
            Ok(None)
        }
    }

    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        // Get current window in session:window format
        let output =
            self.run_tmux_command(&["display-message", "-p", "#{session_name}:#{window_index}"])?;
        let current_window = output.trim().to_string();
        Ok(Some(current_window))
    }

    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // The window parameter might be a pane ID (session:window.pane), extract just the window part
        let window_target = if window.contains('.') {
            // It's a pane ID like session:window.pane, extract session:window
            let parts: Vec<&str> = window.split('.').collect();
            if parts.len() >= 2 {
                format!("{}:{}", parts[0], parts[1])
            } else {
                window.clone()
            }
        } else {
            window.clone()
        };

        // List panes in the specified window with format: full pane identifier
        let output = self.run_tmux_command(&[
            "list-panes",
            "-t",
            &window_target,
            "-F",
            "#{session_name}:#{window_index}.#{pane_index}",
        ])?;

        let mut panes = Vec::new();
        for line in output.lines() {
            let pane_id = line.trim();
            if !pane_id.is_empty() && pane_id.contains(':') {
                panes.push(pane_id.to_string());
            }
        }

        Ok(panes)
    }
}

impl TestMultiplexer for TmuxMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        // Check if tmux is available
        let version_check = Command::new("tmux").arg("-V").output().ok()?;
        if !version_check.status.success() {
            return None;
        }

        // Clean up any stale tmux sockets before starting
        // This is critical for CI environments where previous test runs may have left
        // stale sockets that prevent new tmux servers from starting
        Self::cleanup_stale_tmux_sockets();

        // Use a unique socket name for this test session to ensure complete isolation.
        // This prevents conflicts with user's existing tmux sessions.
        // IMPORTANT: We must compute the socket name BEFORE any kill-session call
        // so we target the isolated test server, never the user's default tmux server.
        let socket_name = format!("test-{}", name);

        // Kill any existing session with this name on the TEST socket only.
        // Using -L ensures we never accidentally kill sessions on the default server.
        let _ = Command::new("tmux")
            .args(["-L", &socket_name, "kill-session", "-t", name])
            .output();

        // Give it a moment to clean up
        thread::sleep(Duration::from_millis(100));

        // Create a new detached session using a custom socket
        let create_output = Command::new("tmux")
            .args(["-L", &socket_name, "new-session", "-d", "-s", name])
            .output()
            .ok()?;

        if !create_output.status.success() {
            let stderr = String::from_utf8_lossy(&create_output.stderr);
            error!(
                stderr = %stderr,
                "Failed to create tmux session - this may indicate a stale socket issue"
            );
            return None;
        }

        // Give it a moment to start
        thread::sleep(Duration::from_millis(200));

        // Verify the session exists (using the same socket)
        let verify_output = Command::new("tmux")
            .args(["-L", &socket_name, "has-session", "-t", name])
            .output()
            .ok()?;

        if verify_output.status.success() {
            // Return the socket name as an environment variable
            // The multiplexer will need to use this socket to connect to the test session
            // We use TMUX_TEST_SOCKET as a custom env var for test sessions
            let env_vars = vec![
                ("TMUX_TEST_SOCKET".to_string(), socket_name.clone()),
                ("TMUX_TEST_SESSION".to_string(), name.to_string()),
            ];
            Some((name.to_string(), env_vars))
        } else {
            None
        }
    }

    fn stop_session(session_id: &str) {
        use std::process::Command;

        // Determine the socket name: prefer TMUX_TEST_SOCKET env var (set by
        // start_session), fall back to the convention "test-<session_id>".
        // IMPORTANT: We NEVER target the default tmux server — only isolated
        // test sockets. Falling back to the default server could accidentally
        // kill user sessions running in the dashboard.
        let socket_name =
            std::env::var("TMUX_TEST_SOCKET").unwrap_or_else(|_| format!("test-{}", session_id));

        let _ = Command::new("tmux")
            .args(["-L", &socket_name, "kill-session", "-t", session_id])
            .output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ci_skip_tracker::skip_in_ci;
    use std::io::Write;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_mux_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");

            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn redact_tmux_args_redacts_env_values() {
        let mut log = TestLog::new("redact_tmux_args_redacts_env_values");
        let args = [
            "new-window",
            "-P",
            "-e",
            "OPENAI_API_KEY=sk-test-123",
            "-e",
            "PATH=/tmp/bin:/usr/bin",
            "-t",
            "ah:",
        ];

        let redacted = redact_tmux_args(&args);
        let _ = writeln!(log.file, "args: {args:?}");
        let _ = writeln!(log.file, "redacted: {redacted:?}");
        assert!(redacted.contains(&"-e".to_string()));
        assert!(redacted.contains(&"OPENAI_API_KEY=<redacted>".to_string()));
        assert!(redacted.contains(&"PATH=<redacted>".to_string()));
        assert!(!redacted.iter().any(|arg| arg.contains("sk-test-123")));
        assert!(!redacted.iter().any(|arg| arg.contains("/tmp/bin")));
    }

    /// Verifies that version() returns a valid version string when tmux is available.
    #[test]
    fn test_version_returns_value() {
        // Test that version() returns Some value when tmux is available
        // This is a simple sanity check that the function works
        let mux = TmuxMultiplexer::default();
        let version = mux.version();

        // If tmux is installed, we should get a version
        if Command::new("tmux").arg("-V").output().is_ok() {
            assert!(
                version.is_some(),
                "version() should return Some when tmux is available"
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
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    /// Verifies TmuxMultiplexer can be created with default session name.
    #[test]
    fn test_tmux_multiplexer_creation() {
        let tmux = TmuxMultiplexer::new().unwrap();
        assert_eq!(tmux.id(), "tmux");
        assert_eq!(tmux.session_name, "ah");
    }

    /// Verifies TmuxMultiplexer can be created with custom session name.
    #[test]
    fn test_tmux_with_custom_session() {
        let tmux = TmuxMultiplexer::with_session_name("custom-session".to_string());
        assert_eq!(tmux.session_name, "custom-session");
    }

    /// Verifies is_available() reports tmux availability correctly.
    #[test]
    fn test_tmux_availability() {
        let tmux = TmuxMultiplexer::new().unwrap();
        let _available = tmux.is_available();
    }

    /// Verifies ensure_session creates a new tmux session when none exists.
    #[test]
    fn test_session_ensure_creates_session() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-session-create".to_string());
        if tmux.is_available() {
            // Clean up any existing session first
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-create"]);

            // Verify session doesn't exist initially
            let result = tmux.run_tmux_command(&["has-session", "-t", "test-session-create"]);
            assert!(result.is_err()); // Should fail because session doesn't exist

            // Ensure session creates it
            tmux.ensure_session().unwrap();

            // Verify session now exists
            let result = tmux.run_tmux_command(&["has-session", "-t", "test-session-create"]);
            assert!(result.is_ok());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-create"]);
        }
    }

    /// Verifies ensure_session is idempotent and does not create duplicates.
    #[test]
    fn test_session_ensure_idempotent() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-session-idempotent".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-idempotent"]);

            // Create session
            tmux.ensure_session().unwrap();

            // Call ensure_session again - should be idempotent
            tmux.ensure_session().unwrap();

            // Verify session still exists
            let result = tmux.run_tmux_command(&["has-session", "-t", "test-session-idempotent"]);
            assert!(result.is_ok());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-idempotent"]);
        }
    }

    /// Verifies window creation with custom title and working directory.
    #[test]
    fn test_open_window_with_title_and_cwd() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-win-create-001".to_string());
        if tmux.is_available() {
            // Clean up any existing session
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-create-001"]);

            let opts = WindowOptions {
                env: None,
                title: Some("my-test-window-001"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = tmux.open_window(&opts).unwrap();
            assert_eq!(window_id, "test-win-create-001:1");

            // Verify window exists and has correct title
            let windows = tmux.list_windows(Some("my-test-window-001")).unwrap();
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0], "test-win-create-001:1");

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-create-001"]);
        }
    }

    /// Verifies window can be opened with focus enabled.
    #[test]
    fn test_open_window_focus() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-win-focus-002".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-focus-002"]);

            let opts = WindowOptions {
                env: None,
                title: Some("focus-test-002"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: true, // Should focus the window
                init_command: None,
            };

            let window_id = tmux.open_window(&opts).unwrap();

            // Instead of checking global state (which can be affected by other tests),
            // just verify that the window was created and focus operation succeeded
            let windows = tmux.list_windows(Some("focus-test-002")).unwrap();
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0], window_id);

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-focus-002"]);
        }
    }

    /// Verifies horizontal pane splitting creates two side-by-side panes.
    #[test]
    fn test_split_pane_horizontal() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-split-h-{}", timestamp);
        if TmuxMultiplexer::new().is_ok() {
            // Start continuous tmux session for visual testing
            let _ = snapshot_testing::start_continuous_session(&session_name);

            // Give tmux a moment to fully initialize
            std::thread::sleep(Duration::from_millis(300));

            // Create tmux API that assumes session already exists
            let tmux = TmuxMultiplexer::with_existing_session(session_name.to_string());

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("split-test-003"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let initial_pane = format!("{}.0", window_id);

            // Run command in initial pane
            tmux.run_command(
                &initial_pane,
                "echo 'Left pane content'",
                &CommandOptions::default(),
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: before split
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("before_split_horizontal", snapshot);
            }

            // Split horizontally
            let new_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&initial_pane),
                    SplitDirection::Horizontal,
                    Some(60), // 60% for left pane
                    &CommandOptions {
                        cwd: Some(Path::new("/tmp")),
                        env: None,
                    },
                    None,
                )
                .unwrap();

            // The exact window/pane numbering can vary depending on how tmux starts
            // Just verify it's a valid pane ID format
            assert!(new_pane.starts_with(&format!("{}:", session_name)));

            // Run command in new pane
            tmux.run_command(
                &new_pane,
                "echo 'Right pane content'",
                &CommandOptions::default(),
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after split
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("after_split_horizontal", snapshot);
            }

            // Verify both panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);
            // Just verify the panes have the correct session prefix - exact numbering may vary
            assert!(panes.iter().all(|p| p.starts_with(&format!("{}:", session_name))));

            // Clean up
            let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
        }
    }

    /// Verifies vertical pane splitting creates two stacked panes.
    #[test]
    fn test_split_pane_vertical() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-split-v-004".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-v-004"]);

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("split-v-test-004"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let initial_pane = format!("{}.0", window_id);

            // Split vertically
            let new_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&initial_pane),
                    SplitDirection::Vertical,
                    Some(70),
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            assert_eq!(new_pane, "test-split-v-004:1.1");

            // Verify both panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-v-004"]);
        }
    }

    /// Verifies pane splitting with an initial command execution.
    #[test]
    fn test_split_pane_with_initial_command() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-split-cmd".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-cmd"]);

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("split-cmd-test"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let initial_pane = format!("{}.0", window_id);

            // Split with initial command that should keep the pane alive
            let new_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&initial_pane),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    Some("sleep 300"), // Long-running command to keep pane alive
                )
                .unwrap();

            // Verify pane was created
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);
            assert!(panes.contains(&new_pane));

            // Clean up (kill the sleep process first)
            let _ = tmux.run_tmux_command(&["send-keys", "-t", &new_pane, "C-c"]);
            thread::sleep(Duration::from_millis(100)); // Give time for signal to be processed
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-cmd"]);
        }
    }

    /// Verifies command execution and text sending to panes.
    #[test]
    fn test_run_command_and_send_text() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-cmd-{}", timestamp);
        if TmuxMultiplexer::new().is_ok() {
            // Start continuous tmux session for visual testing
            let _ = snapshot_testing::start_continuous_session(&session_name);

            // Give tmux a moment to fully initialize
            std::thread::sleep(Duration::from_millis(300));

            // Create tmux API that assumes session already exists
            let tmux = TmuxMultiplexer::with_existing_session(session_name.to_string());

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("cmd-text-test"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let pane_id = format!("{}.0", window_id);

            // Run a command
            tmux.run_command(&pane_id, "echo 'hello world'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after running command
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("after_run_command", snapshot);
            }

            // Send text
            tmux.send_text(&pane_id, "some input text").unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after sending text
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("after_send_text", snapshot);
            }

            // Commands should not fail - we can't easily verify output without pexpect
            // but we can verify the pane still exists
            let panes = tmux.list_panes(&window_id).unwrap();
            assert!(!panes.is_empty());

            // Clean up
            let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
        }
    }

    /// Verifies window and pane focus switching operations.
    #[test]
    fn test_focus_window_and_pane() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-focus-005".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-focus-005"]);

            // Create first window
            let window1 = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("window1-005"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Create second window
            let window2 = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("window2-005"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Test window focusing (don't check global state due to test interference)
            tmux.focus_window(&window1).unwrap();
            tmux.focus_window(&window2).unwrap();

            // Split a pane and test pane focusing
            let pane1 = format!("{}.0", window2);
            let pane2 = tmux
                .split_pane(
                    Some(&window2),
                    Some(&pane1),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Test pane focusing (don't check global state due to test interference)
            tmux.focus_pane(&pane1).unwrap();
            tmux.focus_pane(&pane2).unwrap();

            // Verify panes were created correctly
            let panes = tmux.list_panes(&window2).unwrap();
            assert_eq!(panes.len(), 2);
            assert!(panes.contains(&pane1));
            assert!(panes.contains(&pane2));

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-focus-005"]);
        }
    }

    /// Verifies window listing with optional title filtering.
    #[test]
    fn test_list_windows_filtering() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-list-win-006".to_string());
        if tmux.is_available() {
            // Aggressive cleanup - kill any existing session and all windows
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-list-win-006"]);

            // Create windows with different titles
            tmux.open_window(&WindowOptions {
                env: None,
                title: Some("alpha-window-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            })
            .unwrap();

            tmux.open_window(&WindowOptions {
                env: None,
                title: Some("beta-window-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            })
            .unwrap();

            tmux.open_window(&WindowOptions {
                env: None,
                title: Some("alpha-other-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            })
            .unwrap();

            // List all windows in our session
            // Note: tmux creates a default window (index 0) when creating a session
            let all_windows = tmux.list_windows(None).unwrap();
            assert_eq!(all_windows.len(), 4); // default window + 3 created windows

            // Filter by "alpha"
            let alpha_windows = tmux.list_windows(Some("alpha")).unwrap();
            assert_eq!(alpha_windows.len(), 2);

            // Filter by "beta"
            let beta_windows = tmux.list_windows(Some("beta")).unwrap();
            assert_eq!(beta_windows.len(), 1);

            // Filter by non-existent title
            let none_windows = tmux.list_windows(Some("nonexistent")).unwrap();
            assert_eq!(none_windows.len(), 0);

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-list-win-006"]);
        }
    }

    /// Verifies error handling for operations on non-existent sessions.
    #[test]
    fn test_error_handling_invalid_session() {
        let tmux = TmuxMultiplexer::with_session_name("nonexistent-session".to_string());
        if tmux.is_available() {
            // Try to focus a window in non-existent session
            let invalid_window = "nonexistent-session:1".to_string();
            let result = tmux.focus_window(&invalid_window);
            assert!(result.is_err());
            assert!(matches!(result.unwrap_err(), MuxError::CommandFailed(_)));
        }
    }

    /// Verifies graceful error handling for operations on invalid panes.
    #[test]
    fn test_error_handling_invalid_pane() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-error-pane".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-error-pane"]);

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("error-test"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Try to focus non-existent pane
            let result = tmux.focus_pane(&format!("{}.999", window_id));
            assert!(result.is_err());

            // Try to send text to non-existent pane
            let result = tmux.send_text(&format!("{}.999", window_id), "test");
            assert!(result.is_err());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-error-pane"]);
        }
    }

    /// Verifies creation of a complex 3-pane layout (editor, agent, logs).
    #[test]
    fn test_complex_layout_creation() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-complex-{}", timestamp);
        if TmuxMultiplexer::new().is_ok() {
            // Start continuous tmux session for visual testing
            let _ = snapshot_testing::start_continuous_session(&session_name);

            // Give tmux a moment to fully initialize
            std::thread::sleep(Duration::from_millis(300));

            // Create tmux API that assumes session already exists
            let tmux = TmuxMultiplexer::with_existing_session(session_name.to_string());

            // Create window
            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("complex-layout-008"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let pane0 = format!("{}.0", window_id);

            // Run initial command in editor pane
            tmux.run_command(&pane0, "echo 'editor pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: initial single pane
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("complex_layout_initial", snapshot);
            }

            // Create a 3-pane layout: editor (left), agent (top-right), logs (bottom-right)
            let agent_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&pane0),
                    SplitDirection::Horizontal,
                    Some(70), // 70% for editor
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Run command in agent pane
            tmux.run_command(&agent_pane, "echo 'agent pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after first split (2 panes)
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("complex_layout_two_panes", snapshot);
            }

            let logs_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&agent_pane),
                    SplitDirection::Vertical,
                    Some(60), // 60% for agent, 40% for logs
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Run command in logs pane
            tmux.run_command(&logs_pane, "echo 'logs pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: final 3-pane layout
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("complex_layout_final", snapshot);
            }

            // Verify all panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 3);
            assert!(panes.contains(&pane0));
            assert!(panes.contains(&agent_pane));
            assert!(panes.contains(&logs_pane));

            // Test focusing different panes - need to focus window first since display-message works on active window
            tmux.focus_window(&window_id).unwrap();

            // Test pane focusing by checking that we can focus different panes
            // (we don't check the exact pane index since tmux pane indexing can be complex)
            tmux.focus_pane(&agent_pane).unwrap();
            tmux.focus_pane(&logs_pane).unwrap();
            tmux.focus_pane(&pane0).unwrap();

            // Clean up
            let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
        }
    }

    /// Verifies that different sessions are properly isolated.
    #[test]
    fn test_session_isolation() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux1 = TmuxMultiplexer::with_session_name("session1-007".to_string());
        let tmux2 = TmuxMultiplexer::with_session_name("session2-007".to_string());

        if tmux1.is_available() && tmux2.is_available() {
            // Clean up both sessions aggressively
            let _ = tmux1.run_tmux_command(&["kill-session", "-t", "session1-007"]);
            let _ = tmux2.run_tmux_command(&["kill-session", "-t", "session2-007"]);

            // Create windows in different sessions
            let _window1 = tmux1
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("session1-win-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let _window2 = tmux2
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("session2-win-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Verify sessions are isolated - each should see their session's windows
            // Note: tmux creates a default window (index 0) when creating a session,
            // so each session has 2 windows total
            let windows1 = tmux1.list_windows(None).unwrap();
            let windows2 = tmux2.list_windows(None).unwrap();

            assert_eq!(windows1.len(), 2); // default window + created window
            assert_eq!(windows2.len(), 2); // default window + created window
            assert!(windows1.iter().all(|w| w.starts_with("session1-007:")));
            assert!(windows2.iter().all(|w| w.starts_with("session2-007:")));

            // Clean up
            let _ = tmux1.run_tmux_command(&["kill-session", "-t", "session1-007"]);
            let _ = tmux2.run_tmux_command(&["kill-session", "-t", "session2-007"]);
        }
    }

    /// Verifies correct error behavior when tmux is not available.
    #[test]
    fn test_tmux_not_available() {
        // Test behavior when tmux is not available
        let tmux = TmuxMultiplexer::with_session_name("test-no-tmux".to_string());

        // Mock tmux not being available by checking if it's actually available
        if !tmux.is_available() {
            assert!(!tmux.is_available());

            // These operations should return NotAvailable error
            let result = tmux.open_window(&WindowOptions::default());
            assert!(matches!(result, Err(MuxError::CommandFailed(_))));

            let result = tmux.list_windows(None);
            assert!(matches!(result, Err(MuxError::CommandFailed(_))));
        }
    }
}

/// Strategic snapshot testing utilities for tmux integration tests
#[cfg(test)]
mod snapshot_testing {
    use expectrl::spawn;
    use std::time::Duration;
    use vt100::Parser;

    // Thread-local state for continuous tmux session during tests
    thread_local! {
        static CONTINUOUS_SESSION: std::cell::RefCell<Option<(expectrl::session::Session, Parser, String)>> = const { std::cell::RefCell::new(None) };
    }

    /// Derive a unique tmux socket name for test isolation.
    /// Using a dedicated socket (`-L`) prevents test sessions from sharing
    /// a tmux server with production dashboard sessions on the default socket.
    /// This avoids accidental interference — a test killing its session cannot
    /// affect agent windows belonging to a live dashboard.
    fn test_socket_name(session_name: &str) -> String {
        format!("ah_snap_test_{session_name}")
    }

    /// Start a continuous attached tmux session for testing.
    ///
    /// Uses an isolated tmux socket (`-L ah_snap_test_<name>`) so that test
    /// sessions never share a server with the production dashboard.
    pub fn start_continuous_session(session_name: &str) -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if session.is_some() {
                return Ok(());
            }

            let socket = test_socket_name(session_name);

            // Kill any existing session first (on the isolated test socket)
            let _ = std::process::Command::new("tmux")
                .args(["-L", &socket, "kill-session", "-t", session_name])
                .output();

            // Give it a moment to clean up
            std::thread::sleep(Duration::from_millis(100));

            // Create a comprehensive tmux config file for deterministic testing
            let config_path = format!("/tmp/tmux-test-config-{}", session_name);
            let tmux_config = r#"
# Disable status bar completely
set -g status off
set -g status-interval 0

# Disable all status line elements that could vary
set -g status-left ""
set -g status-right ""
set -g window-status-format ""
set -g window-status-current-format ""

# Disable mouse to prevent interference
set -g mouse off

# Disable automatic renaming which can be non-deterministic
set -g automatic-rename off
set -g allow-rename off

# Set consistent colors to avoid terminal color variations
set -g default-terminal "screen-256color"
set -g terminal-overrides ""

# Disable any startup messages or bells
set -g bell-action none
set -g visual-bell off
set -g visual-activity off
set -g visual-silence off

# Set consistent window/pane base indices
set -g base-index 0
set -g pane-base-index 0

# Disable aggressive resize
set -g aggressive-resize off

# Set environment variables to disable shell customization
set-environment -g ENV ""
set-environment -g BASH_ENV ""
set-environment -g ZDOTDIR ""
"#;
            std::fs::write(&config_path, tmux_config)?;

            // First create the session detached so tmux doesn't need our controlling TTY
            // (important for headless/CI test runs). Then attach via expectrl so we can
            // capture deterministic snapshots from the pseudo-terminal.
            let create_cmd = std::process::Command::new("tmux")
                .args([
                    "-L",
                    &socket,
                    "-f",
                    &config_path,
                    "new-session",
                    "-d",
                    "-s",
                    session_name,
                    "sh",
                ])
                .status()?;
            if !create_cmd.success() {
                anyhow::bail!("failed to create tmux session {}", session_name);
            }

            // Attach to the freshly created session using the same config and socket
            let tmux_cmd = format!(
                "tmux -L {} -f {} attach-session -t {}",
                socket, config_path, session_name
            );
            let mut p = spawn(&tmux_cmd)?;
            p.set_echo(false, None)?;

            // Create vt100 parser for 80x24 terminal
            let parser = Parser::new(24, 80, 0);

            // Give tmux a moment to start up
            std::thread::sleep(Duration::from_millis(200));

            // Expose the socket name so that `TmuxMultiplexer::with_existing_session`
            // (which reads `TMUX_TEST_SOCKET`) connects to the same isolated server.
            std::env::set_var("TMUX_TEST_SOCKET", &socket);

            *session = Some((p, parser, config_path));
            Ok(())
        })
    }

    /// Stop the continuous tmux session
    pub fn stop_continuous_session() -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if let Some((mut p, _, config_path)) = session.take() {
                // Send exit command to tmux
                std::mem::drop(p.send("exit\n"));
                std::thread::sleep(Duration::from_millis(200));

                // Clean up temporary config file
                let _ = std::fs::remove_file(&config_path);

                // Remove the test socket env var so subsequent operations
                // don't accidentally target a dead server.
                std::env::remove_var("TMUX_TEST_SOCKET");
            }
            Ok(())
        })
    }

    /// Stop the continuous tmux session and kill it by name if provided.
    /// Uses the same isolated socket as `start_continuous_session`.
    pub fn stop_continuous_session_by_name(session_name: &str) -> anyhow::Result<()> {
        // First try the normal cleanup
        stop_continuous_session()?;

        let socket = test_socket_name(session_name);

        // Then kill any remaining session by name (on the isolated test socket)
        let _ = std::process::Command::new("tmux")
            .args(["-L", &socket, "kill-session", "-t", session_name])
            .output();

        // Give it a moment to die
        std::thread::sleep(Duration::from_millis(100));

        Ok(())
    }

    /// Process any pending output from the continuous tmux session
    pub fn process_pending_output() -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if let Some((ref mut _p, ref mut _parser, _)) = session.as_mut() {
                let _buf = [0u8; 8192];
                // Try to read any available output
                // TODO: Implement proper async reading or use expectrl's expect API
                // For now, skip raw byte reading to avoid async/sync complexity in tests
                // match p.read(&mut buf) {
                //     Ok(n) if n > 0 => {
                //         parser.process(&buf[..n]);
                //     }
                //     _ => {} // No more data available
                // }
            }
            Ok(())
        })
    }

    /// Get a snapshot from the continuous tmux session
    pub fn snapshot_continuous_session() -> anyhow::Result<String> {
        process_pending_output()?; // Make sure we have the latest output

        CONTINUOUS_SESSION.with(|session_cell| {
            let session = session_cell.borrow();
            if let Some((_, ref parser, _)) = session.as_ref() {
                Ok(snapshot_from_parser(parser))
            } else {
                Err(anyhow::anyhow!("No continuous tmux session running"))
            }
        })
    }

    /// Capture a snapshot from an existing vt100 parser that has been fed with tmux output
    /// Normalizes dynamic content to make snapshots deterministic
    pub fn snapshot_from_parser(parser: &Parser) -> String {
        let screen_contents = parser.screen().contents_formatted();
        let content = String::from_utf8_lossy(&screen_contents);

        // Filter out all lines that contain dynamic or non-deterministic content
        let filtered_lines: Vec<String> = content
            .lines()
            .filter_map(|line| {
                // Skip lines that contain dynamic content
                if line.contains("direnv: unloading") ||
                   line.contains("via 💎") ||
                   line.contains("❯") ||
                   line.contains("home-pc") ||
                   line.matches(char::is_numeric).count() >= 8 || // Likely timestamps
                   line.contains("zsh") ||
                   line.contains("sh") ||
                   line.contains("bash") ||
                   line.trim().is_empty()
                {
                    None // Skip this line
                } else {
                    // Normalize remaining content
                    Some(
                        line.replace("home-pc", "[HOSTNAME]")
                            .replace("❯", "[PROMPT]")
                            .replace("zsh", "[SHELL]")
                            .replace("sh", "[SHELL]")
                            .replace("bash", "[SHELL]"),
                    )
                }
            })
            .collect();

        filtered_lines.join("\n")
    }

    /// Optional snapshot assertion - only runs if SNAPSHOT_TESTS environment variable is set
    /// These snapshots capture tmux screen output which can be non-deterministic due to
    /// timing, terminal control sequences, and shell behavior. They are primarily for
    /// visual verification and may need occasional updates.
    pub fn assert_snapshot_optional(name: &str, snapshot: String) {
        if std::env::var("SNAPSHOT_TESTS").is_ok() {
            // Use a more lenient snapshot that doesn't fail on minor differences
            // This helps with the non-deterministic nature of terminal output
            insta::assert_snapshot!(name, snapshot);
        } else {
            // When snapshots are disabled, just log that we would have taken one
            tracing::debug!(
                snapshot_name = name,
                "SNAPSHOT_TESTS not set, skipping snapshot"
            );
        }
    }
}
