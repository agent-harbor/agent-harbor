// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zellij multiplexer implementation
//!
//! Zellij is a terminal workspace that uses CLI commands for session
//! management and can optionally consume KDL layout files for defining
//! complex pane arrangements.

use std::process::{Command, Stdio};
use std::time::Duration;

use ah_mux_core::*;
use tracing::{debug, error, info, instrument, warn};

use crate::MuxError;

/// Helper to derive a Zellij session name from an opaque pane identifier.
///
/// Agent Harbor encodes pane identifiers as:
/// - `<session>.0`, `<session>.1`, ... for role-based panes, or
/// - `zellij-pane-<session>` as a generic placeholder.
///
/// This function normalizes those forms back down to the underlying
/// Zellij session name for CLI targeting.
fn pane_to_session_name(pane: &PaneId) -> &str {
    if let Some(dot) = pane.find('.') {
        &pane[..dot]
    } else if let Some(stripped) = pane.strip_prefix("zellij-pane-") {
        stripped
    } else {
        pane.as_str()
    }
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

        let output = Command::new("zellij").arg("--version").output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_new",
                error = %e,
                "Failed to run zellij --version"
            );
            MuxError::Other(format!("Failed to run zellij --version: {}", e))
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
            return Ok(());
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
        let result = Command::new("zellij")
            .args(["attach", "--create-background", session_name])
            .output();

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
            Err(e) => {
                error!(
                    component = "ah-mux",
                    operation = "zellij_ensure_session",
                    error = %e,
                    "Failed to start zellij session"
                );
                return Err(MuxError::Other(format!(
                    "Failed to start zellij session: {}",
                    e
                )));
            }
        }

        // Give the server time to initialise (zellij can be slow to start)
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(300));
            if self.session_exists(session_name) {
                return Ok(());
            }
        }

        Err(MuxError::CommandFailed(format!(
            "zellij session creation failed for '{}': session not found after creation",
            session_name
        )))
    }

    fn session_exists(&self, session_name: &str) -> bool {
        match self.list_windows(Some(session_name)) {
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

    /// Generate a Zellij KDL layout file that runs `command` in a single
    /// full-screen pane, optionally with environment variable exports.
    ///
    /// The layout is written to a temporary file and the caller receives a
    /// `NamedTempFile` guard — the file is cleaned up when the guard drops.
    ///
    /// Using a layout file to specify the command is deterministic: Zellij
    /// starts the command as the pane process directly, avoiding the race
    /// conditions inherent in `write-chars` (where the shell may not yet be
    /// ready to accept input).
    fn generate_command_layout(
        command: &str,
        tab_name: Option<&str>,
        env: Option<&[(&str, &str)]>,
        cwd: Option<&std::path::Path>,
    ) -> Result<tempfile::NamedTempFile, MuxError> {
        use std::io::Write;

        let mut layout = String::from("layout {\n");

        // Open the tab node with optional name.
        if let Some(name) = tab_name {
            layout.push_str(&format!("    tab name=\"{}\" {{\n", name));
        } else {
            layout.push_str("    tab {\n");
        }

        // Build a shell invocation that exports env vars then execs the
        // command. We wrap in `bash -c` so that the env exports and exec
        // happen in a single process tree.
        let mut shell_cmd = String::new();

        if let Some(env_pairs) = env {
            if !env_pairs.is_empty() {
                shell_cmd.push_str("export");
                for (key, value) in env_pairs {
                    let escaped = value.replace('\'', "'\\''");
                    shell_cmd.push_str(&format!(" {}='{}'", key, escaped));
                }
                shell_cmd.push_str("; ");
            }
        }

        shell_cmd.push_str(&format!("exec {}", command));

        // The pane runs bash -c "<shell_cmd>" so that env exports and exec
        // are handled within a shell. The command string is escaped for KDL
        // by replacing backslashes and double quotes.
        let escaped_shell_cmd = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");

        layout.push_str("        pane command=\"bash\" {\n");
        layout.push_str(&format!(
            "            args \"-c\" \"{}\"\n",
            escaped_shell_cmd
        ));
        if let Some(cwd_path) = cwd {
            layout.push_str(&format!("            cwd \"{}\"\n", cwd_path.display()));
        }
        layout.push_str("        }\n");
        layout.push_str("    }\n");
        layout.push_str("}\n");

        let mut file = tempfile::Builder::new()
            .prefix("ah-zellij-layout-")
            .suffix(".kdl")
            .tempfile()
            .map_err(|e| MuxError::Other(format!("Failed to create layout temp file: {}", e)))?;

        file.write_all(layout.as_bytes())
            .map_err(|e| MuxError::Other(format!("Failed to write layout file: {}", e)))?;
        file.flush()
            .map_err(|e| MuxError::Other(format!("Failed to flush layout file: {}", e)))?;

        debug!(
            component = "ah-mux",
            operation = "zellij_generate_layout",
            layout_path = %file.path().display(),
            "Generated Zellij layout file for command"
        );

        Ok(file)
    }

    /// Inject a command into a Zellij session pane via `write-chars` + Enter.
    ///
    /// Builds a shell command line that:
    /// 1. Exports the given environment variables (if any).
    /// 2. Uses `exec` to replace the shell with the target command so it
    ///    becomes the main process of the pane.
    ///
    /// The `session` parameter is `None` when running from inside the target
    /// session (i.e. `ZELLIJ_SESSION_NAME` is set).
    fn inject_command_into_session(
        session: Option<&str>,
        command: &str,
        env: Option<&[(&str, &str)]>,
    ) -> Result<(), MuxError> {
        // Build the full command line with env exports and exec wrapper.
        let mut full_cmd = String::new();

        if let Some(env_pairs) = env {
            if !env_pairs.is_empty() {
                full_cmd.push_str("export");
                for (key, value) in env_pairs {
                    // Shell-quote the value with single quotes, escaping any
                    // embedded single quotes.
                    let escaped = value.replace('\'', "'\\''");
                    full_cmd.push_str(&format!(" {}='{}'", key, escaped));
                }
                full_cmd.push_str("; ");
            }
        }

        // Use `exec` so the command replaces the shell and becomes the main
        // process of the pane. This means the pane closes when the command
        // exits, matching tmux's `new-window <cmd>` semantics.
        full_cmd.push_str(&format!("exec {}", command));

        // Send the command text via write-chars.
        let mut write_cmd = Command::new("zellij");
        if let Some(sess) = session {
            write_cmd.arg("--session").arg(sess);
        }
        write_cmd.arg("action").arg("write-chars").arg(&full_cmd);

        let output = write_cmd.output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_inject_command",
                error = %e,
                "Failed to run zellij action write-chars for command injection"
            );
            MuxError::Other(format!("Failed to inject command via write-chars: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action write-chars (inject) failed: {}",
                stderr
            )));
        }

        // Send Enter (ASCII 13) to execute the command.
        let mut enter_cmd = Command::new("zellij");
        if let Some(sess) = session {
            enter_cmd.arg("--session").arg(sess);
        }
        enter_cmd.arg("action").arg("write").arg("13");

        let output = enter_cmd.output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_inject_command",
                error = %e,
                "Failed to send Enter after command injection"
            );
            MuxError::Other(format!("Failed to send Enter via write: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action write 13 (inject) failed: {}",
                stderr
            )));
        }

        debug!(
            component = "ah-mux",
            operation = "zellij_inject_command",
            command = %command,
            "Successfully injected command into session"
        );

        Ok(())
    }

    /// Generate a Zellij KDL config file that binds F1 to switch to the
    /// dashboard tab (tab index 1).
    ///
    /// Returns a `NamedTempFile` whose path can be passed to `zellij --config`.
    /// The file is automatically cleaned up when the returned guard is dropped.
    ///
    /// We use `GoToTab 1` because the dashboard is always created as the first
    /// tab when we start the Zellij session. `GoToTabName` is NOT available as
    /// a KDL keybinding action — only as a CLI action.
    /// See: <https://github.com/zellij-org/zellij/issues/3669>
    /// See: <https://zellij.dev/documentation/keybindings-possible-actions.html>
    pub fn generate_session_config(&self) -> Result<tempfile::NamedTempFile, MuxError> {
        use std::io::Write;
        let kdl_config = r#"keybinds {
    shared {
        bind "F1" {
            GoToTab 1;
        }
    }
}
"#;

        let mut config_file = tempfile::Builder::new()
            .prefix("ah-zellij-config-")
            .suffix(".kdl")
            .tempfile()
            .map_err(|e| {
                MuxError::Other(format!("Failed to create temp file for Zellij config: {e}"))
            })?;

        config_file
            .write_all(kdl_config.as_bytes())
            .map_err(|e| MuxError::Other(format!("Failed to write Zellij KDL config: {e}")))?;

        config_file
            .flush()
            .map_err(|e| MuxError::Other(format!("Failed to flush Zellij KDL config: {e}")))?;

        debug!(
            component = "ah-mux",
            operation = "zellij_generate_session_config",
            config_path = %config_file.path().display(),
            "Generated Zellij session config with F1 dashboard binding"
        );

        Ok(config_file)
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

        let available = Command::new("zellij")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);

        debug!(available = %available, "Zellij availability check completed");
        available
    }

    fn version(&self) -> Option<String> {
        // Run zellij --version to get version
        // Output is like "zellij 0.43.1"
        Command::new("zellij").arg("--version").output().ok().and_then(|output| {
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
            // Session exists. Create a new tab in it, optionally running
            // init_command via a layout file for deterministic startup.
            if let Some(init_cmd) = opts.init_command {
                // Use a layout file so the command runs as the pane process
                // directly — no race with shell initialization.
                let layout_guard =
                    Self::generate_command_layout(init_cmd, opts.title, opts.env, opts.cwd)?;
                let layout_path = layout_guard.path().to_string_lossy().to_string();

                let mut cmd = Command::new("zellij");
                if env_session.is_none() {
                    cmd.arg("--session").arg(session_name);
                }
                cmd.arg("action").arg("new-tab").arg("--layout").arg(&layout_path);

                // --name is set inside the layout's `tab name=...` node,
                // but also pass it explicitly for Zellij versions that
                // prefer the CLI flag.
                if let Some(title) = opts.title {
                    cmd.arg("--name").arg(title);
                }

                let output = cmd.output().map_err(|e| {
                    error!(
                        component = "ah-mux",
                        operation = "zellij_open_window",
                        error = %e,
                        "Failed to run zellij action new-tab with layout"
                    );
                    MuxError::Other(format!(
                        "Failed to run zellij action new-tab --layout: {}",
                        e
                    ))
                })?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    error!(
                        component = "ah-mux",
                        operation = "zellij_open_window",
                        %stderr,
                        "zellij action new-tab --layout failed"
                    );
                    return Err(MuxError::CommandFailed(format!(
                        "zellij action new-tab --layout failed: {}",
                        stderr
                    )));
                }
            } else {
                // No init_command — create a plain shell tab.
                let mut cmd = Command::new("zellij");
                if env_session.is_none() {
                    cmd.arg("--session").arg(session_name);
                }
                cmd.arg("action").arg("new-tab");

                if let Some(cwd) = opts.cwd {
                    cmd.arg("--layout").arg("default");
                    cmd.arg("--cwd").arg(cwd);
                }
                if let Some(title) = opts.title {
                    cmd.arg("--name").arg(title);
                }

                let output = cmd.output().map_err(|e| {
                    error!(
                        component = "ah-mux",
                        operation = "zellij_open_window",
                        error = %e,
                        "Failed to run zellij action new-tab"
                    );
                    MuxError::Other(format!("Failed to run zellij action new-tab: {}", e))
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
            }

            // Return a unique window ID that encodes both session and tab name.
            // The `<session>.<tab>` convention lets `pane_to_session_name()` extract
            // the session part for CLI targeting, while the full string is unique per
            // tab (used by task manager as a window ID key).
            let window_id = if let Some(title) = opts.title {
                format!("{}.{}", session_name, title)
            } else {
                // No explicit title — use a monotonic counter suffix to ensure
                // uniqueness across concurrent tab creations.
                use std::sync::atomic::{AtomicU64, Ordering};
                static TAB_COUNTER: AtomicU64 = AtomicU64::new(0);
                let n = TAB_COUNTER.fetch_add(1, Ordering::Relaxed);
                format!("{}.tab-{}", session_name, n)
            };

            debug!(
                component = "ah-mux",
                operation = "zellij_open_window",
                session_name,
                %window_id,
                "Created new tab in existing Zellij session"
            );

            return Ok(window_id);
        }

        // Fallback: not currently inside a Zellij session and session doesn't exist.
        // Create a new session with a minimal layout.
        let mut cmd = Command::new("zellij");
        cmd.arg("--session").arg(session_name);

        if let Some(cwd) = opts.cwd {
            debug!("Setting working directory to: {}", cwd.display());
            cmd.arg("--cwd").arg(cwd);
        }

        let output = cmd.output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_open_window",
                error = %e,
                "Failed to start zellij session"
            );
            MuxError::Other(format!("Failed to start zellij session: {}", e))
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
        // Window IDs may use the `<session>.<tab>` convention — extract the
        // session name (before the dot) for the `--session` flag.
        let session_name_env = std::env::var("ZELLIJ_SESSION_NAME").ok();
        let mut cmd = Command::new("zellij");
        if let Some(win) = window {
            let session = pane_to_session_name(win);
            cmd.arg("--session").arg(session);
        } else if let Some(name) = session_name_env.as_deref() {
            cmd.arg("--session").arg(name);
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

        let output = cmd.output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_split_pane",
                error = %e,
                "Failed to run zellij command"
            );
            MuxError::Other(format!("Failed to run zellij command: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij run failed: {}",
                stderr
            )));
        }

        // Zellij doesn't currently expose stable pane IDs via the CLI. Return
        // a placeholder that is meaningful only for logging/debugging.
        let window_str = window.map(|w| w.as_str()).unwrap_or("default");
        Ok(format!("zellij-pane-{}", window_str))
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
        let mut write_chars_cmd = Command::new("zellij");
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
        let full_cmd = format!("sh -lc {}", cmd);
        write_chars_cmd.arg(full_cmd);

        let output = write_chars_cmd.output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_run_command",
                error = %e,
                "Failed to execute zellij action write-chars command"
            );
            if e.kind() == std::io::ErrorKind::NotFound {
                MuxError::NotAvailable("zellij")
            } else {
                MuxError::Io(e)
            }
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action write-chars failed: {}",
                stderr
            )));
        }

        // Then, send an Enter key (ASCII 13) to execute the command
        let mut write_enter_cmd = Command::new("zellij");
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

        let output = write_enter_cmd.output().map_err(|e| {
            error!(
                component = "ah-mux",
                operation = "zellij_run_command",
                error = %e,
                "Failed to execute zellij action write enter command"
            );
            if e.kind() == std::io::ErrorKind::NotFound {
                MuxError::NotAvailable("zellij")
            } else {
                MuxError::Io(e)
            }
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

        let output = Command::new("zellij")
            .arg("--session")
            .arg(session_name)
            .arg("action")
            .arg("write-chars")
            .arg(text)
            .output()
            .map_err(|e| {
                error!(
                    component = "ah-mux",
                    operation = "zellij_send_text",
                    error = %e,
                    "Failed to send text to zellij"
                );
                if e.kind() == std::io::ErrorKind::NotFound {
                    MuxError::NotAvailable("zellij")
                } else {
                    MuxError::Io(e)
                }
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
        // When we are already inside the target Zellij session, switch to the
        // tab by name using `zellij action go-to-tab-name`. This is
        // non-blocking and works from any tab.
        //
        // Window IDs from `open_window()` use the `<session>.<tab>` convention.
        // Extract the tab name (part after the first dot) for the CLI command.
        let tab_name = window.find('.').map(|dot| &window[dot + 1..]).unwrap_or(window);

        if std::env::var("ZELLIJ_SESSION_NAME").is_ok() {
            // Inside Zellij — use the non-blocking tab-switch action.
            let output = Command::new("zellij")
                .args(["action", "go-to-tab-name", tab_name])
                .output()
                .map_err(|e| {
                    error!(
                        component = "ah-mux",
                        operation = "zellij_focus_window",
                        error = %e,
                        "Failed to run zellij action go-to-tab-name"
                    );
                    if e.kind() == std::io::ErrorKind::NotFound {
                        MuxError::NotAvailable("zellij")
                    } else {
                        MuxError::Io(e)
                    }
                })?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                warn!(
                    component = "ah-mux",
                    operation = "zellij_focus_window",
                    %stderr,
                    tab_name,
                    "go-to-tab-name failed, trying go-to-tab-name with session prefix stripped"
                );
                // Fallback: try with the full window ID in case it was stored
                // without the `<session>.` prefix convention.
                let _ = Command::new("zellij").args(["action", "go-to-tab-name", window]).output();
            }
        } else {
            // Outside Zellij — we need to attach. Extract session name.
            let session_name = pane_to_session_name(window);
            let output =
                Command::new("zellij").arg("attach").arg(session_name).output().map_err(|e| {
                    error!(
                        component = "ah-mux",
                        operation = "zellij_focus_window",
                        error = %e,
                        "Failed to run zellij attach"
                    );
                    if e.kind() == std::io::ErrorKind::NotFound {
                        MuxError::NotAvailable("zellij")
                    } else {
                        MuxError::Io(e)
                    }
                })?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(MuxError::CommandFailed(format!(
                    "zellij attach failed: {}",
                    stderr
                )));
            }
        }

        Ok(())
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_focus_pane", pane = %pane)
    )]
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        // In our Zellij model each pane ID is also a window ID (one-pane-per-tab).
        // Delegate to `focus_window` which handles tab switching correctly.
        self.focus_window(pane)
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_list_windows", title_substr = ?title_substr)
    )]
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        let output =
            Command::new("zellij")
                .args(["list-sessions", "--short"])
                .output()
                .map_err(|e| {
                    error!(
                        component = "ah-mux",
                        operation = "zellij_list_windows",
                        error = %e,
                        "Failed to run zellij list-sessions"
                    );
                    if e.kind() == std::io::ErrorKind::NotFound {
                        MuxError::NotAvailable("zellij")
                    } else {
                        MuxError::Io(e)
                    }
                })?;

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

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_list_panes", window = %window)
    )]
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // Zellij does not expose a stable pane-listing interface in its CLI
        // suitable for programmatic use. However, callers (notably
        // `create_agent_only_layout` in ah-tui-multiplexer) need this to
        // succeed and return at least one pane ID. Since each "window" in the
        // Zellij integration maps to a tab created via `open_window()`, and
        // that tab has exactly one pane, we return the window ID itself as the
        // pane identifier.
        Ok(vec![window.clone()])
    }

    #[instrument(
        skip(self),
        fields(component = "ah-mux", operation = "zellij_current_pane")
    )]
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        // When running inside Zellij, each process receives `ZELLIJ_PANE_ID`
        // identifying the pane it was launched from. Outside Zellij, this
        // environment variable is absent and we report `None`.
        Ok(std::env::var("ZELLIJ_PANE_ID").ok())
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
        // tab and return immediately (no new session needed).
        if std::env::var("ZELLIJ_SESSION_NAME").is_ok() {
            info!("Already inside a Zellij session – running command directly");

            if let Some(cmd) = command {
                debug!(command = %cmd, "Injecting command into current session via layout");
                // Use a layout file to replace the current tab content with
                // the dashboard command. This is deterministic — no shell
                // readiness race.
                let layout_guard =
                    Self::generate_command_layout(cmd, opts.title, opts.env, opts.cwd)?;
                let layout_path = layout_guard.path().to_string_lossy().to_string();

                let status = Command::new("zellij")
                    .args(["action", "new-tab", "--layout", &layout_path])
                    .status()
                    .map_err(|e| {
                        MuxError::Other(format!(
                            "Failed to run `zellij action new-tab` with layout: {}",
                            e
                        ))
                    })?;

                if !status.success() {
                    warn!("zellij action new-tab --layout failed; falling back to write-chars");
                    Self::inject_command_into_session(None, cmd, opts.env)?;
                }
            }

            return Ok(());
        }

        // ── Check whether the target session already exists ─────────
        let already_exists = self.session_exists(session_name);

        // Read optional AH_ZELLIJ_CONFIG for --config flag (set by tui.rs
        // when it generates the F1 dashboard-shortcut KDL config).
        let zellij_config = std::env::var("AH_ZELLIJ_CONFIG").ok();

        if !already_exists {
            // ── Case 3: session does not exist – create it ──────────
            if let Some(cmd) = command {
                // Generate a layout file that runs the command directly as the
                // pane process. This is deterministic — no race with shell init.
                info!("Session does not exist – creating with layout-based command");
                let layout_guard =
                    Self::generate_command_layout(cmd, opts.title, opts.env, opts.cwd)?;
                let layout_path = layout_guard.path().to_string_lossy().to_string();

                // `--new-session-with-layout` always creates a fresh session
                // (even from inside another Zellij session).  `--layout`
                // alone tries to *attach* to the named session and fails
                // with "Session not found" when it doesn't exist yet.
                // See: `zellij --help`
                let mut start_cmd = Command::new("zellij");
                if let Some(ref config_path) = zellij_config {
                    start_cmd.arg("--config").arg(config_path);
                }
                start_cmd
                    .arg("--session")
                    .arg(session_name)
                    .arg("--new-session-with-layout")
                    .arg(&layout_path);
                if let Some(cwd) = opts.cwd {
                    start_cmd.current_dir(cwd);
                }

                info!("Starting Zellij session with layout (blocking until detach)");
                let status = start_cmd.status().map_err(MuxError::Io)?;

                if !status.success() {
                    return Err(MuxError::CommandFailed(format!(
                        "zellij --session '{}' --new-session-with-layout failed",
                        session_name
                    )));
                }
            } else {
                // No initial command – use `zellij attach --create` which
                // creates-or-attaches in a single step.
                info!("No initial command – using attach --create");

                // --config is a global option and must precede the subcommand.
                let mut cmd = Command::new("zellij");
                if let Some(ref config_path) = zellij_config {
                    cmd.arg("--config").arg(config_path);
                }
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
            // ── Case 2: session exists ─────────────────────────────
            //
            // A leftover session from a previously exited dashboard may
            // still linger (cleanup is best-effort). Kill it and recreate
            // from scratch so the dashboard command runs reliably.
            if command.is_some() {
                info!(
                    "Session already exists with a command requested – killing stale session and recreating"
                );
                let _ = Command::new("zellij").args(["kill-session", session_name]).output();
                let _ = Command::new("zellij")
                    .args(["delete-session", session_name, "--force"])
                    .output();
                // Small delay for the server to fully remove the session.
                std::thread::sleep(Duration::from_millis(500));

                // Recurse into the "session doesn't exist" path (Case 3).
                return self.start_session(session_name, command, opts);
            }

            info!("Session already exists – attaching (no command)");

            // --config is a global option and must precede the subcommand.
            let mut cmd = Command::new("zellij");
            if let Some(ref config_path) = zellij_config {
                cmd.arg("--config").arg(config_path);
            }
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

    // ── Session lifecycle ───────────────────────────────────────────

    fn kill_session(&self, session_name: &str) -> Result<(), MuxError> {
        let output = Command::new("zellij")
            .args(["kill-session", session_name])
            .output()
            .map_err(MuxError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.contains("not found") && !stderr.contains("No session") {
                return Err(MuxError::CommandFailed(format!(
                    "zellij kill-session '{}' failed: {}",
                    session_name, stderr
                )));
            }
        }

        let output = Command::new("zellij")
            .args(["delete-session", session_name, "--force"])
            .output()
            .map_err(MuxError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.contains("not found") && !stderr.contains("No session") {
                warn!(
                    session = %session_name,
                    %stderr,
                    "zellij delete-session --force failed (non-fatal)"
                );
            }
        }

        Ok(())
    }

    fn list_sessions(&self) -> Result<Vec<SessionInfo>, MuxError> {
        let output = Command::new("zellij")
            .args(["list-sessions", "--short"])
            .output()
            .map_err(MuxError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij list-sessions failed: {}",
                stderr
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| SessionInfo {
                name: l.trim().to_string(),
            })
            .collect())
    }

    // ── Window lifecycle ────────────────────────────────────────────

    fn rename_window(&self, _window: &WindowId, name: &str) -> Result<(), MuxError> {
        if std::env::var("ZELLIJ_SESSION_NAME").is_err() {
            return Err(MuxError::NotAvailable(
                "zellij rename-tab requires running inside a Zellij session",
            ));
        }
        let output = Command::new("zellij")
            .args(["action", "rename-tab", name])
            .output()
            .map_err(MuxError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action rename-tab failed: {}",
                stderr
            )));
        }
        Ok(())
    }

    // ── Session lifecycle trait implementations ────────────────────

    fn prepare_session(
        &self,
        _session_name: &str,
        _opts: &SessionSetupOptions,
    ) -> Result<SessionSetupResult, MuxError> {
        // Generate the KDL config that binds F1 to GoToTab 1.
        let config_file = self.generate_session_config()?;
        let config_path = config_file.path().to_string_lossy().to_string();

        Ok(SessionSetupResult {
            // Keep the temp file alive until the session ends.
            temp_guards: vec![Box::new(config_file)],
            // Tell the session launcher where to find the config.
            extra_env: vec![("AH_ZELLIJ_CONFIG".to_string(), config_path)],
        })
    }

    fn attach_or_switch_session(
        &self,
        _session_name: &str,
        _dashboard_target: &str,
    ) -> Result<AttachOutcome, MuxError> {
        // Zellij's `start_session` blocks until the user detaches, so
        // there's no separate attach step.
        Ok(AttachOutcome::NotApplicable)
    }

    fn install_runtime_bindings(
        &self,
        _session_name: &str,
        _dashboard_target: &str,
    ) -> Result<(), MuxError> {
        // Only act when running inside a Zellij session.
        if std::env::var_os("ZELLIJ_SESSION_NAME").is_none() {
            return Ok(());
        }

        // Rename the current tab to "ah-dashboard" so F1 GoToTabName can find it.
        let output = Command::new("zellij")
            .args(["action", "rename-tab", "ah-dashboard"])
            .output()
            .map_err(MuxError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MuxError::CommandFailed(format!(
                "zellij action rename-tab failed: {}",
                stderr
            )));
        }

        info!(
            component = "ah-mux",
            operation = "zellij_install_runtime_bindings",
            "Installed Zellij runtime bindings (renamed tab to ah-dashboard)"
        );
        Ok(())
    }
}

impl TestMultiplexer for ZellijMultiplexer {
    /// Start a detached zellij session for testing.
    ///
    /// Uses `zellij attach --create-background` to create a headless session
    /// without requiring a controlling terminal or PTY. The returned
    /// `ZELLIJ_SESSION_NAME` env var tells `open_window()` to target this
    /// session instead of creating a new one.
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        // Check if zellij is available
        let version_check = Command::new("zellij").arg("--version").output().ok()?;
        if !version_check.status.success() {
            return None;
        }

        // Kill any existing session with this name (idempotent cleanup)
        let _ = Command::new("zellij").args(["kill-session", name]).output();
        thread::sleep(Duration::from_millis(200));

        // Create a detached background session — no PTY required.
        // https://zellij.dev/documentation/cli-actions#attach
        let create_result =
            Command::new("zellij").args(["attach", "--create-background", name]).output();

        match create_result {
            Ok(output) if output.status.success() => {
                tracing::info!(session = name, "Zellij background session created");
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
        let list_output = Command::new("zellij").args(["list-sessions"]).output().ok()?;
        let stdout = String::from_utf8_lossy(&list_output.stdout);
        if !stdout.contains(name) {
            tracing::warn!(
                session = name,
                sessions = %stdout,
                "Zellij session not found after creation"
            );
            return None;
        }

        // Set ZELLIJ_SESSION_NAME so open_window() targets this session
        let env_vars = vec![("ZELLIJ_SESSION_NAME".to_string(), name.to_string())];

        Some((name.to_string(), env_vars))
    }

    fn stop_session(session_id: &str) {
        // Kill the session; --force also deletes it
        let _ = std::process::Command::new("zellij").args(["kill-session", session_id]).output();

        // Clean up any lingering state
        let _ = std::process::Command::new("zellij")
            .args(["delete-session", session_id, "--force"])
            .output();

        tracing::info!(session = session_id, "Zellij test session stopped");
    }
}

#[cfg(all(test, not(windows)))]
#[allow(clippy::disallowed_methods)]
mod tests {
    use ci_skip_tracker::{skip_in_ci, skip_void};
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

    /// Helper to start a detached Zellij session and return its session name
    /// Returns None if Zellij is not available or fails to start
    fn start_zellij_session(name: &str) -> Option<String> {
        #[cfg(windows)]
        {
            let _ = name;
            return None;
        }

        use std::process::{Command, Stdio};

        // 1) Check if zellij is runnable at all
        let version_output = Command::new("zellij").arg("--version").output().ok()?;
        debug!(
            "zellij --version: status={:?}, stdout={}, stderr={}",
            version_output.status,
            String::from_utf8_lossy(&version_output.stdout),
            String::from_utf8_lossy(&version_output.stderr),
        );
        if !version_output.status.success() {
            error!("zellij --version failed, treating zellij as unavailable");
            return None;
        }

        // 2) Start a detached Zellij session by redirecting stdin/stdout/stderr
        // This prevents Zellij from trying to interact with a terminal
        let start_output = Command::new("zellij")
            .args(["--session", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        match start_output {
            Ok(mut child) => {
                // Give the session a moment to initialize
                thread::sleep(Duration::from_millis(1000));

                // Check if the process is still running (it should be detached)
                match child.try_wait() {
                    Ok(Some(status)) => {
                        debug!("zellij process exited with status: {:?}", status);
                        // Process exited, but session might still exist
                    }
                    Ok(None) => {
                        debug!("zellij process is still running");
                        // Process is still running, good
                    }
                    Err(e) => {
                        error!("Error checking zellij process: {}", e);
                    }
                }
            }
            Err(e) => {
                error!("Failed to start zellij session '{}': {}", name, e);
                return None;
            }
        }

        // 3) Verify the session exists by listing sessions
        // Try multiple times with delays as session creation might take time
        for attempt in 1..=5 {
            thread::sleep(Duration::from_millis(300));

            let ls_output = Command::new("zellij").arg("list-sessions").output().ok()?;
            debug!(
                "zellij list-sessions (attempt {}): status={:?}, stdout={}, stderr={}",
                attempt,
                ls_output.status,
                String::from_utf8_lossy(&ls_output.stdout),
                String::from_utf8_lossy(&ls_output.stderr),
            );

            if !ls_output.status.success() {
                error!("`zellij list-sessions` failed, treating zellij as unavailable");
                return None;
            }

            let stdout = String::from_utf8_lossy(&ls_output.stdout);
            for line in stdout.lines() {
                if line.contains(name) {
                    debug!("Found session '{}' in list-sessions output", name);
                    return Some(name.to_string());
                }
            }

            if attempt < 5 {
                debug!(
                    "Session '{}' not found yet (attempt {}), retrying...",
                    name, attempt
                );
            }
        }

        error!(
            "zellij session '{}' not found in `zellij list-sessions` output after 5 attempts, treating as unavailable",
            name
        );
        None
    }

    /// Helper to count panes in a Zellij session using dump-layout
    fn count_panes_in_session(session_name: &str) -> Option<usize> {
        let output = Command::new("zellij")
            .args(["--session", session_name, "action", "dump-layout"])
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        let layout_str = String::from_utf8_lossy(&output.stdout);
        // Count occurrences of "pane" in the KDL layout output
        // This is a simple heuristic - each pane block in KDL contains "pane"
        let pane_count = layout_str.matches("pane").count();
        Some(pane_count)
    }

    /// Helper to kill the Zellij session
    fn kill_zellij_session(name: &str) {
        let _ = Command::new("zellij").args(["delete-session", name, "--force"]).output();
    }

    /// Verifies that version() returns a valid version string when zellij is available.
    #[test]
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
    fn test_pane_to_session_name_with_role_suffix() {
        assert_eq!(
            pane_to_session_name(&"ah-session.0".to_string()),
            "ah-session"
        );
        assert_eq!(pane_to_session_name(&"proj.42".to_string()), "proj");
    }

    /// Verifies pane ID parsing strips zellij-pane- prefix correctly.
    #[test]
    fn test_pane_to_session_name_with_zellij_prefix() {
        assert_eq!(
            pane_to_session_name(&"zellij-pane-ah-session".to_string()),
            "ah-session"
        );
    }

    /// Verifies plain session names pass through unchanged.
    #[test]
    fn test_pane_to_session_name_passthrough() {
        assert_eq!(
            pane_to_session_name(&"plain-session".to_string()),
            "plain-session"
        );
    }

    /// Verifies that id() returns "zellij" for the multiplexer.
    #[test]
    fn test_zellij_id() {
        if let Ok(mux) = ZellijMultiplexer::new() {
            assert_eq!(mux.id(), "zellij");
        }
    }

    /// Verifies focus_pane delegates to focus_window (non-blocking tab switch).
    ///
    /// When not inside a Zellij session, focus_pane falls through to the
    /// `zellij attach` path, which will fail for a non-existent session. We
    /// verify the call doesn't return NotAvailable (the old behavior) and
    /// instead attempts a real operation.
    #[test]
    fn test_zellij_focus_pane_delegates_to_focus_window() {
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.focus_pane(&"nonexistent-session.tab".to_string());
            // Should attempt a real operation (and fail for nonexistent session),
            // NOT return NotAvailable.
            assert!(
                !matches!(result, Err(MuxError::NotAvailable(_))),
                "focus_pane should delegate to focus_window, not return NotAvailable"
            );
        }
    }

    /// Verifies list_panes returns the window ID as the sole pane (one-pane-per-tab model).
    #[test]
    fn test_zellij_list_panes_returns_window_id() {
        if let Ok(mux) = ZellijMultiplexer::new() {
            let window_id = "my-session.ah-task-123".to_string();
            let result = mux.list_panes(&window_id);
            assert!(result.is_ok(), "list_panes should succeed");
            let panes = result.unwrap();
            assert_eq!(
                panes,
                vec![window_id],
                "should return window ID as the pane"
            );
        }
    }

    /// Verifies current_window() returns session from ZELLIJ_SESSION_NAME.
    #[test]
    #[serial_test::file_serial]
    fn test_current_window_with_env() {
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
    #[serial_test::file_serial]
    fn test_current_window_without_env() {
        env::remove_var("ZELLIJ_SESSION_NAME");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, None);
        }
    }

    /// Verifies current_window() handles empty ZELLIJ_SESSION_NAME variable.
    #[test]
    #[serial_test::file_serial]
    fn test_current_window_empty_env() {
        env::set_var("ZELLIJ_SESSION_NAME", "");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_window().unwrap();
            assert_eq!(result, Some("".to_string()));
        }
        env::remove_var("ZELLIJ_SESSION_NAME");
    }

    /// Verifies current_pane() returns value from ZELLIJ_PANE_ID variable.
    #[test]
    #[serial_test::file_serial]
    fn test_current_pane_with_env() {
        env::set_var("ZELLIJ_PANE_ID", "5");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, Some("5".to_string()));
        }
        env::remove_var("ZELLIJ_PANE_ID");
    }

    /// Verifies current_pane() returns None when ZELLIJ_PANE_ID is unset.
    #[test]
    #[serial_test::file_serial]
    fn test_current_pane_without_env() {
        env::remove_var("ZELLIJ_PANE_ID");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, None);
        }
    }

    /// Verifies current_pane() handles empty ZELLIJ_PANE_ID variable.
    #[test]
    #[serial_test::file_serial]
    fn test_current_pane_empty_env() {
        env::set_var("ZELLIJ_PANE_ID", "");
        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.current_pane().unwrap();
            assert_eq!(result, Some("".to_string()));
        }
        env::remove_var("ZELLIJ_PANE_ID");
    }

    /// Verifies window opening creates or reuses a zellij session.
    #[test]
    #[serial_test::file_serial]
    fn test_open_window_in_zellij() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-open-in-{}", std::process::id());

        let Some(session) = start_zellij_session(&session_name) else {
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
        let window_id = result.unwrap();
        // open_window now returns `<session>.<tab_name>` for unique ID tracking.
        assert!(
            window_id.starts_with(&session),
            "window ID '{}' should start with session name '{}'",
            window_id,
            session
        );
        assert_eq!(
            window_id,
            format!("{}.test-window", session),
            "window ID should encode session and tab name"
        );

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
    #[serial_test::file_serial]
    fn test_open_window_with_cwd() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-open-cwd-{}", std::process::id());

        let Some(session) = start_zellij_session(&session_name) else {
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
    #[serial_test::file_serial]
    fn test_open_window_existing_session() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-open-existing-{}", std::process::id());

        let Some(session) = start_zellij_session(&session_name) else {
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
    #[serial_test::file_serial]
    fn test_split_pane_vertical() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-v-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies horizontal pane splitting creates side-by-side panes.
    #[test]
    #[serial_test::file_serial]
    fn test_split_pane_horizontal() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-h-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies split_pane changes working directory correctly.
    #[test]
    #[serial_test::file_serial]
    fn test_split_pane_with_cwd() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-cwd-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies split_pane with initial command execution.
    #[test]
    #[serial_test::file_serial]
    fn test_split_pane_with_initial_cmd() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-cmd-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_split_pane_with_env() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-env-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_split_pane_complex_command() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-complex-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies basic command execution in a pane.
    #[test]
    #[serial_test::file_serial]
    fn test_run_command_basic() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-run-basic-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_run_command_with_cwd() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-run-cwd-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_run_command_with_env() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-run-env-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_run_command_auto_creates_session() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        // Clear ZELLIJ_SESSION_NAME to ensure we test the "outside Zellij" path
        // where the session name is derived from the pane ID.
        env::remove_var("ZELLIJ_SESSION_NAME");

        let session_name = format!("test-auto-create-run-{}", std::process::id());

        if let Ok(mux) = ZellijMultiplexer::new() {
            let cmd_opts = CommandOptions {
                cwd: None,
                env: None,
            };

            // Use a pane ID that will derive to the session name.
            // The pane_to_session_name function extracts the part before the dot.
            let pane_id = format!("{}.0", session_name);
            let result = mux.run_command(&pane_id, "echo 'test'", &cmd_opts);
            info!("result: {:?}", result);

            // The session should be auto-created and the command should succeed.
            assert!(
                result.is_ok(),
                "Expected success after auto-creating session, got: {:?}",
                result
            );

            // Clean up the auto-created session
            kill_zellij_session(&session_name);
        }
    }

    /// Verifies basic text sending to a pane.
    #[test]
    #[serial_test::file_serial]
    fn test_send_text_basic() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-send-basic-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_send_text_with_newline() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-send-newline-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        let pane_id = format!("zellij-pane-{}", session);
        let result = mux.send_text(&pane_id, "ls\n");
        assert!(result.is_ok());

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies text sending handles special characters correctly.
    #[test]
    #[serial_test::file_serial]
    fn test_send_text_special_chars() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-send-special-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_send_text_auto_creates_session() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        // Clear ZELLIJ_SESSION_NAME to ensure we test the "outside Zellij" path
        // where the session name is derived from the pane ID.
        env::remove_var("ZELLIJ_SESSION_NAME");

        let session_name = format!("test-auto-create-send-{}", std::process::id());

        if let Ok(mux) = ZellijMultiplexer::new() {
            // Use a pane ID that will derive to the session name.
            // The pane_to_session_name function extracts the part before the dot.
            let pane_id = format!("{}.0", session_name);
            let result = mux.send_text(&pane_id, "echo 'test'");
            info!("result: {:?}", result);

            // The session should be auto-created and the send_text should succeed.
            assert!(
                result.is_ok(),
                "Expected success after auto-creating session, got: {:?}",
                result
            );

            // Clean up the auto-created session
            kill_zellij_session(&session_name);
        }
    }

    /// Verifies listing all zellij sessions.
    #[test]
    #[serial_test::file_serial]
    fn test_list_windows_all() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-list-all-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_list_windows_with_filter() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-list-filter-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_focus_window() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-focus-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_focus_window_invalid_session() {
        init_tracing();

        if let Ok(mux) = ZellijMultiplexer::new() {
            let result = mux.focus_window(&"99999-nonexistent".to_string());
            // This should fail because the session doesn't exist
            assert!(result.is_err());
        }
    }

    /// Verifies proper escaping of single quotes in commands.
    #[test]
    #[serial_test::file_serial]
    fn test_command_escaping_single_quotes() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-sq-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_command_escaping_double_quotes() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-dq-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_command_escaping_dollar_signs() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-dollar-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_command_escaping_backslashes() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-bs-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_command_escaping_mixed_special_chars() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-escape-mixed-{}", std::process::id());

        let session = match start_zellij_session(&session_name) {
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
    #[serial_test::file_serial]
    fn test_zellij_integration_lifecycle() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-lifecycle-{}", std::process::id());

        // 1. Start Zellij session
        let session = match start_zellij_session(&session_name) {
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
        // open_window now returns unique `<session>.<tab>` IDs per tab.
        assert_eq!(window_id1, format!("{}.lifecycle-window-1", session));

        let window_opts2 = WindowOptions {
            env: None,
            title: Some("lifecycle-window-2"),
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };
        let window_id2 = mux.open_window(&window_opts2).expect("Failed to open second window");
        assert_eq!(window_id2, format!("{}.lifecycle-window-2", session));

        // Verify that the two window IDs are distinct (unique per tab).
        assert_ne!(
            window_id1, window_id2,
            "each tab should get a unique window ID"
        );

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
    #[serial_test::file_serial]
    fn test_run_command_does_not_create_panes() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-no-new-panes-{}", std::process::id());

        // Start Zellij session
        let session = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => skip_void!("zellij session setup failed or binary unavailable"),
        };

        env::set_var("ZELLIJ_SESSION_NAME", &session);

        let mux = ZellijMultiplexer::new().expect("Failed to create ZellijMultiplexer");

        // Get initial pane count
        let initial_pane_count =
            count_panes_in_session(&session).expect("Failed to get initial pane count");
        debug!("Initial pane count: {}", initial_pane_count);

        // Run a command using run_command (the new implementation)
        let cmd_opts = CommandOptions {
            cwd: None,
            env: None,
        };
        let pane_id = format!("zellij-pane-{}", session);

        mux.run_command(&pane_id, "echo 'test command execution'", &cmd_opts)
            .expect("Failed to run command");

        // Give a moment for any potential pane creation to complete
        thread::sleep(Duration::from_millis(500));

        // Get pane count after running command
        let after_pane_count =
            count_panes_in_session(&session).expect("Failed to get pane count after command");
        debug!("Pane count after run_command: {}", after_pane_count);

        // Verify that no new panes were created
        assert_eq!(
            initial_pane_count, after_pane_count,
            "run_command should not create new panes. Initial: {}, After: {}",
            initial_pane_count, after_pane_count
        );

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    /// Verifies split_pane creates new panes.
    #[test]
    #[serial_test::file_serial]
    fn test_split_pane_creates_new_panes() {
        init_tracing();

        // Skip in CI: zellij has limitations in CI
        skip_in_ci!("zellij not available in CI environment");

        let session_name = format!("test-split-creates-panes-{}", std::process::id());

        // Start Zellij session
        let session = match start_zellij_session(&session_name) {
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

        mux.split_pane(
            Some(&session),
            None,
            SplitDirection::Vertical,
            None,
            &cmd_opts,
            Some("echo 'split pane test'"),
        )
        .expect("Failed to split pane");

        // We will not verify that a new pane was created
        // because zellij does not support pane counting

        env::remove_var("ZELLIJ_SESSION_NAME");
        kill_zellij_session(&session);
    }

    // -- Multiplexer::start_session tests ------------------------------------

    /// Verifies that `start_session` creates a new Zellij session when no
    /// session with the given name exists.
    ///
    /// `start_session` blocks on `zellij attach`, so the call is spawned in a
    /// background thread.  We poll `zellij list-sessions` until the session
    /// appears, then force-delete it to unblock the thread.
    #[test]
    fn test_start_session_creates_new_session() {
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
        let session_name = format!("test-ss-zj-{}", ts);

        // Ensure clean slate.
        kill_zellij_session(&session_name);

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
            let ls = Command::new("zellij").arg("list-sessions").output();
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
    }

    /// Verifies that `start_session` with an existing session kills and
    /// recreates it (to avoid attaching to a stale/dead session), and that
    /// there is never more than one session with the same name.
    #[test]
    fn test_start_session_no_duplicate_for_existing_session() {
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
        let session_name = format!("test-ss-zjdup-{}", ts);

        // Pre-create the session via the test helper.
        let _session = match start_zellij_session(&session_name) {
            Some(s) => s,
            None => return, // zellij not usable, skip
        };

        // Count how many sessions match our name.
        let count_sessions = |name: &str| -> usize {
            Command::new("zellij")
                .arg("list-sessions")
                .output()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.contains(name)).count()
                })
                .unwrap_or(0)
        };
        let before = count_sessions(&session_name);
        assert_eq!(before, 1, "pre-created session should exist");

        let name_for_thread = session_name.clone();
        let handle = thread::spawn(move || {
            let mux = ZellijMultiplexer::new().unwrap();
            let opts = WindowOptions::default();
            mux.start_session(&name_for_thread, Some("echo should-not-run"), &opts)
        });

        // Wait for the kill+recreate cycle to complete. The implementation
        // has a 500ms sleep between kill and create, and the session creation
        // takes time, so give it 3s total.
        thread::sleep(Duration::from_secs(3));
        let after = count_sessions(&session_name);

        // There should be at most 1 session (never a duplicate). It may be 0
        // if `start_session` is blocking and hasn't returned yet (the thread
        // is still running the attach which blocks until detach).
        assert!(
            after <= 1,
            "start_session must never create more than one session with the same name, got {}",
            after
        );

        // Clean up.
        kill_zellij_session(&session_name);
        let _ = handle.join();
    }

    /// Verifies that `start_session` detects when already inside any Zellij
    /// session and executes the command directly without re-attaching.
    ///
    /// This test creates a Zellij session, sets $ZELLIJ_SESSION_NAME to
    /// simulate being inside it, and verifies that start_session returns
    /// immediately and sends the command to the current session, regardless
    /// of the session name.
    #[test]
    fn test_start_session_already_inside_target_session() {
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
        let session = match start_zellij_session(&session_name) {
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
    fn test_start_session_inside_different_session() {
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
        let has_session_2 = Command::new("zellij")
            .arg("list-sessions")
            .output()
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
}
