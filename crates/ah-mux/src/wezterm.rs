// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WezTerm multiplexer implementation
//!
//! WezTerm is a modern, GPU-accelerated terminal emulator with excellent
//! CLI automation support via the `wezterm cli` command.
//!
//! This implementation follows the WezTerm Multiplexer Integration Spec to provide
//! reliable automated session layout creation, pane targeting, key injection and
//! task focusing across platforms.
//!
//! ## Terminology Note
//!
//! There is an important terminology discrepancy between the `Multiplexer` trait
//! and WezTerm's CLI:
//!
//! - **Multiplexer "window"** → **WezTerm "tab"** (what users see as tabs in the terminal)
//! - **Multiplexer "pane"** → **WezTerm "pane"** (splits within a tab)
//! - **WezTerm "window"** → **GUI window** (the actual desktop window containing multiple tabs)
//!
//! This implementation internally uses WezTerm's terminology (tabs) but exposes
//! the Multiplexer trait interface (windows), performing the necessary translation.

use ah_process_output::ReliableOutput;
use std::process::Command;

use crate::pane_env::{LaunchPlan, PaneEnvLauncher, Word, path_then};
use crate::utils::sanitize_command_for_logging;
use ah_mux_core::*;
use serde_json::Value;
use tracing::{debug, error, info, instrument, trace, warn};

use crate::MuxError;
use ah_mux_core::TestMultiplexer;

/// Resolve the WezTerm mux-server unix socket path for the current process.
///
/// Resolution priority (first match wins):
/// 1. `WEZTERM_TEST_UNIX_SOCKET` — explicit override set by the test harness so
///    each test gets its own private `wezterm-mux-server`. This is the WezTerm
///    analogue of [`crate::tmux::resolve_tmux_socket`] /
///    [`crate::zellij::resolve_zellij_socket_dir`].
/// 2. `WEZTERM_UNIX_SOCKET` — the upstream WezTerm-honoured environment
///    variable. Both `wezterm cli` and `wezterm-mux-server` consult it.
/// 3. `None` — production: let WezTerm pick its default socket.
pub fn resolve_wezterm_socket_path() -> Option<String> {
    if let Ok(socket) = std::env::var("WEZTERM_TEST_UNIX_SOCKET") {
        return Some(socket);
    }
    if let Some(runtime_dir) = resolve_wezterm_process_runtime_dir() {
        return Some(runtime_dir.join("srv.sock").to_string_lossy().into_owned());
    }
    if let Ok(socket) = std::env::var("WEZTERM_UNIX_SOCKET") {
        return Some(socket);
    }
    None
}

/// Resolve the test-only runtime directory for WezTerm child processes.
///
/// WezTerm's mux server uses `$XDG_RUNTIME_DIR/wezterm/pid` even when its unix
/// socket is overridden. The Xvfb harness therefore supplies a private root
/// through `WEZTERM_TEST_RUNTIME_ROOT`; every nextest process derives its own
/// runtime below that root. Applying it only to WezTerm children preserves the
/// parent's runtime namespace for AgentHarborFS and other services.
fn resolve_wezterm_process_runtime_dir() -> Option<std::path::PathBuf> {
    if let Some(runtime_dir) =
        std::env::var_os("WEZTERM_TEST_RUNTIME_DIR").filter(|value| !value.is_empty())
    {
        return Some(runtime_dir.into());
    }

    let runtime_root =
        std::env::var_os("WEZTERM_TEST_RUNTIME_ROOT").filter(|value| !value.is_empty())?;
    let runtime_dir =
        std::path::PathBuf::from(runtime_root).join(format!("process-{}", std::process::id()));
    if let Err(err) = std::fs::create_dir_all(&runtime_dir) {
        warn!(
            path = %runtime_dir.display(),
            error = %err,
            "failed to create private WezTerm process runtime"
        );
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) =
            std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
        {
            warn!(
                path = %runtime_dir.display(),
                error = %err,
                "failed to secure private WezTerm process runtime"
            );
            return None;
        }
    }
    Some(runtime_dir)
}

fn configure_wezterm_child_environment(
    cmd: &mut Command,
    socket: Option<&str>,
    runtime_dir: Option<&str>,
) {
    if let Some(socket) = socket {
        cmd.env("WEZTERM_UNIX_SOCKET", socket);
    }
    if let Some(runtime_dir) = runtime_dir {
        cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    }
}

/// Build a `Command` that invokes `wezterm` and propagates the per-test
/// mux-server socket override (`WEZTERM_UNIX_SOCKET`) into the child process.
///
/// All test code (and any production paths that need to honour the test
/// override) must funnel through this helper so the spawned `wezterm cli`
/// reaches the mux-server we just brought up rather than whatever default
/// the user might have running.
pub fn wezterm_command() -> Command {
    let mut cmd = Command::new("wezterm");
    let socket = resolve_wezterm_socket_path();
    let runtime_dir = resolve_wezterm_process_runtime_dir();
    configure_wezterm_child_environment(
        &mut cmd,
        socket.as_deref(),
        runtime_dir.as_deref().and_then(std::path::Path::to_str),
    );
    cmd
}

fn wezterm_mux_server_command() -> Command {
    let mut cmd = Command::new("wezterm-mux-server");
    let socket = resolve_wezterm_socket_path();
    let runtime_dir = resolve_wezterm_process_runtime_dir();
    configure_wezterm_child_environment(
        &mut cmd,
        socket.as_deref(),
        runtime_dir.as_deref().and_then(std::path::Path::to_str),
    );
    cmd
}

/// The `bash -c` script of a pane split with a command: run the command
/// (`$1`) in this shell and, if it succeeds, replace the shell with an
/// interactive login shell so the pane stays open.
///
/// The command is never spliced into this script. It is the positional
/// parameter after it, and `eval "$1"` parses it on its own, exactly as
/// `bash -c "$command"` would, so the caller's quoting reaches the shell
/// unchanged and a comment or a trailing newline in it cannot swallow the
/// `exec`.
const WEZTERM_PANE_COMMAND_THEN_LOGIN_SHELL: &str = r#"eval "$1" && exec bash -l"#;

/// WezTerm's client may lose a single connection attempt while a busy mux
/// server is draining several spawn/title requests. Listing is read-only, so a
/// short retry is safe and avoids treating transient socket backpressure as a
/// dead server.
fn is_transient_mux_connection_failure(stderr: &str) -> bool {
    stderr.contains("failed to connect")
        || stderr.contains("after spawning server failed to connect")
        || stderr.contains("Connection refused")
}

/// The launcher a split pane runs, given to `wezterm cli split-pane` after
/// `--` as `sh <launcher>` (see [`crate::pane_env`]).
///
/// WezTerm sends the words after `--` to its mux server as a vector
/// (`CommandBuilder::from_argv`) and execs them with no shell (`wezterm cli
/// split-pane --help`: "Instead of executing your shell, run PROG";
/// <https://wezterm.org/cli/cli/split-pane.html>). The mux server starts the
/// pane from its own environment, not the caller's, so the launcher exports
/// this process's `PATH` and then the pane's variables (a `PATH` among them
/// wins). It is a private file: no value is on the argv of `wezterm cli` or of
/// any process of the pane, where any local user could read it.
///
/// The launcher then execs the pane's program as an argv, nothing spliced into
/// shell text: with a command, `bash -c` runs
/// [`WEZTERM_PANE_COMMAND_THEN_LOGIN_SHELL`] with the command as `$1`, so the
/// caller's quoting reaches the shell unchanged; without one, a login shell.
fn split_pane_launcher(
    env: Option<&[(&str, &str)]>,
    initial_cmd: Option<&str>,
) -> Result<PaneEnvLauncher, MuxError> {
    let path = std::env::var("PATH").unwrap_or_default();
    let exec = match initial_cmd {
        // `bash` is the script's `$0`, as for a plain `bash -c`.
        Some(command) => vec![
            Word::Literal("bash".into()),
            Word::Flag("-c"),
            Word::Literal(WEZTERM_PANE_COMMAND_THEN_LOGIN_SHELL.into()),
            Word::Literal("bash".into()),
            Word::Literal(command.into()),
        ],
        None => vec![Word::Literal("bash".into()), Word::Flag("-l")],
    };
    PaneEnvLauncher::create(
        &path_then(&path, env),
        &LaunchPlan {
            before_exec: None,
            exec,
        },
    )
}

/// WezTerm multiplexer implementation
#[derive(Debug)]
pub struct WezTermMultiplexer {
    /// WezTerm version string for feature compatibility
    version: String,
}

impl WezTermMultiplexer {
    /// Create a new WezTerm multiplexer instance
    #[instrument]
    pub fn new() -> Result<Self, MuxError> {
        info!("Initializing WezTerm multiplexer");

        let version = Self::check_version()?;

        // Test CLI connectivity - if this fails, propagate the detailed error
        if let Err(e) = Self::test_cli_connectivity() {
            error!("WezTerm CLI connectivity test failed: {}", e);
            return Err(e);
        }

        info!(
            "WezTerm multiplexer initialized successfully (version: {})",
            version
        );
        Ok(Self { version })
    }

    /// Test CLI connectivity as per spec requirement
    fn test_cli_connectivity() -> Result<(), MuxError> {
        let output = wezterm_command()
            .arg("cli")
            .arg("--prefer-mux")
            .arg("list")
            .reliable_output()
            .map_err(|e| MuxError::Other(format!("CLI test failed: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);

            // Check for specific connection errors
            if stderr.contains("failed to connect") || stderr.contains("gui-sock") {
                return Err(MuxError::ConfigurationError(
                    "WezTerm CLI could not connect to running WezTerm instance. \
                     Make sure WezTerm is running and CLI access is enabled. \
                     You may need to start WezTerm with multiplexer support or configure \
                     the Unix domain socket in your WezTerm config."
                        .to_string(),
                ));
            }

            return Err(MuxError::Other(format!(
                "CLI not responsive - stderr: {}, stdout: {}",
                stderr, stdout
            )));
        }

        Ok(())
    }

    /// Parse JSON response from WezTerm CLI commands
    fn parse_json_response(output: &[u8]) -> Result<Value, MuxError> {
        let json_str = String::from_utf8_lossy(output);
        trace!("WezTerm CLI JSON response: {}", json_str);
        serde_json::from_str(&json_str).map_err(|e| {
            MuxError::Other(format!(
                "Failed to parse JSON response '{}': {}",
                json_str, e
            ))
        })
    }

    /// General listing function for WezTerm - returns all windows with their tabs and panes
    ///
    /// This function executes `wezterm cli list --format json` once and returns the
    /// parsed result for use by other functions like `list_windows`, `list_panes`,
    /// and `find_tab_for_pane_id`.
    #[instrument(skip(self))]
    fn list_all_entities(&self) -> Result<Value, MuxError> {
        info!("Retrieving complete WezTerm entity listing");

        const MAX_ATTEMPTS: usize = 3;
        for attempt in 1..=MAX_ATTEMPTS {
            let output = wezterm_command()
                .arg("cli")
                .arg("--prefer-mux")
                .arg("list")
                .arg("--format")
                .arg("json")
                .reliable_output()
                .map_err(|e| {
                    error!("Failed to execute wezterm cli list command: {}", e);
                    MuxError::Other(format!("Failed to list wezterm entities: {}", e))
                })?;

            if output.status.success() {
                let entities_json = Self::parse_json_response(&output.stdout)?;
                debug!("WezTerm entity listing retrieved successfully");
                info!("Successfully retrieved complete WezTerm entity listing");
                return Ok(entities_json);
            }

            let stderr = String::from_utf8_lossy(&output.stderr);
            if attempt < MAX_ATTEMPTS && is_transient_mux_connection_failure(&stderr) {
                warn!(
                    attempt,
                    max_attempts = MAX_ATTEMPTS,
                    "WezTerm list hit a transient mux connection failure; retrying"
                );
                std::thread::sleep(std::time::Duration::from_millis(250));
                continue;
            }

            error!("WezTerm list command failed: {}", stderr);
            return Err(MuxError::CommandFailed(format!(
                "wezterm list failed after {attempt} attempt(s): {stderr}"
            )));
        }

        unreachable!("WezTerm list retry loop always returns")
    }

    /// Find the tab containing a given pane ID
    ///
    /// Returns the tab ID (as a string) that contains the specified pane.
    /// WezTerm CLI list returns a flat array where each object represents a pane
    /// with window_id, tab_id, and pane_id fields at the top level.
    #[instrument(skip(self))]
    pub fn find_tab_for_pane_id(&self, pane_id: &str) -> Result<String, MuxError> {
        info!("Finding tab for pane ID: {}", pane_id);

        let entities = self.list_all_entities()?;
        let panes = entities
            .as_array()
            .ok_or_else(|| MuxError::Other("Expected JSON array from wezterm list".to_string()))?;

        let target_pane_id = pane_id
            .parse::<u64>()
            .map_err(|e| MuxError::Other(format!("Invalid pane ID format '{}': {}", pane_id, e)))?;

        for pane_obj in panes {
            // Each object in the array is a pane with window_id, tab_id, and pane_id at the top level
            if let Some(found_pane_id) = pane_obj.get("pane_id").and_then(|id| id.as_u64()) {
                if found_pane_id == target_pane_id {
                    // Found the pane, now get the tab ID
                    if let Some(tab_id) = pane_obj.get("tab_id").and_then(|id| id.as_u64()) {
                        let tab_id_str = tab_id.to_string();
                        debug!("Found pane {} in tab {}", pane_id, tab_id_str);
                        info!(
                            "Successfully found tab {} for pane ID {}",
                            tab_id_str, pane_id
                        );
                        return Ok(tab_id_str);
                    } else {
                        return Err(MuxError::Other(format!(
                            "Pane {} found but object has no valid tab_id",
                            pane_id
                        )));
                    }
                }
            }
        }

        error!("Pane ID {} not found in any tab", pane_id);
        Err(MuxError::Other(format!(
            "Pane ID {} not found in any tab",
            pane_id
        )))
    }

    /// Set window title explicitly using WezTerm CLI
    pub fn set_window_title(&self, window: &WindowId, title: &str) -> Result<(), MuxError> {
        debug!("Setting WezTerm window title: {} -> {}", window, title);

        let output = wezterm_command()
            .arg("cli")
            .arg("--prefer-mux")
            .arg("set-window-title")
            .arg("--window-id")
            .arg(window)
            .arg(title)
            .reliable_output()
            .map_err(|e| {
                error!("Failed to set WezTerm window title: {}", e);
                MuxError::Other(format!("Failed to set wezterm window title: {}", e))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("WezTerm set-window-title failed: {}", stderr);
            // Don't return error - title setting is not critical
        }

        Ok(())
    }

    /// Set tab title explicitly using WezTerm CLI
    pub fn set_tab_title(&self, window_id: &str, title: &str) -> Result<(), MuxError> {
        debug!(
            "Setting WezTerm tab title for pane: {} -> {}",
            window_id, title
        );

        // Find the tab that contains this pane
        let tab_id = self.find_tab_for_pane_id(window_id)?;
        debug!("Found tab ID {} for pane ID {}", tab_id, window_id);

        let output = wezterm_command()
            .arg("cli")
            .arg("--prefer-mux")
            .arg("set-tab-title")
            .arg("--tab-id")
            .arg(&tab_id)
            .arg(title)
            .reliable_output()
            .map_err(|e| {
                error!("Failed to set WezTerm tab title: {}", e);
                MuxError::Other(format!("Failed to set wezterm tab title: {}", e))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("WezTerm set-tab-title failed: {}", stderr);
            // Don't return error - title setting is not critical
        }

        Ok(())
    }

    /// Kill a specific pane (for cleanup operations)
    pub fn kill_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        info!("Killing WezTerm pane: {}", pane);

        let output = wezterm_command()
            .arg("cli")
            .arg("--prefer-mux")
            .arg("kill-pane")
            .arg("--pane-id")
            .arg(pane)
            .reliable_output()
            .map_err(|e| {
                error!("Failed to kill WezTerm pane: {}", e);
                MuxError::Other(format!("Failed to kill wezterm pane: {}", e))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("WezTerm kill-pane failed: {}", stderr);
            return Err(MuxError::CommandFailed(format!(
                "wezterm kill-pane failed: {}",
                stderr
            )));
        }

        debug!("WezTerm pane '{}' killed", pane);
        info!("Successfully killed WezTerm pane: {}", pane);
        Ok(())
    }

    /// Get version info for feature compatibility checks
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Focus a tab in WezTerm (corresponds to Multiplexer "window")
    #[instrument(skip(self))]
    pub fn focus_tab(&self, window: &WindowId) -> Result<(), MuxError> {
        info!("Focusing WezTerm tab for pane: {}", window);
        debug!("Focusing WezTerm tab for pane: {}", window);

        // Find the tab that contains this pane
        let tab_id = self.find_tab_for_pane_id(window)?;
        debug!("Found tab ID {} for pane ID {}", tab_id, window);

        let output = wezterm_command()
            .arg("cli")
            .arg("--prefer-mux")
            .arg("activate-tab")
            .arg("--tab-id")
            .arg(&tab_id)
            .reliable_output()
            .map_err(|e| {
                error!(
                    "Failed to activate WezTerm tab '{}' for pane '{}': {}",
                    tab_id, window, e
                );
                MuxError::Other(format!("Failed to activate wezterm tab: {}", e))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(
                "WezTerm activate-tab failed for tab '{}' (pane '{}'): {}",
                tab_id, window, stderr
            );
            return Err(MuxError::CommandFailed(format!(
                "wezterm activate-tab failed: {}",
                stderr
            )));
        }

        debug!("WezTerm tab '{}' focused for pane '{}'", tab_id, window);
        info!("Successfully focused WezTerm tab for pane: {}", window);
        Ok(())
    }

    /// List WezTerm tabs (corresponds to Multiplexer "windows")
    #[instrument(skip(self))]
    pub fn list_tabs(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        info!("Listing WezTerm tabs with title filter: {:?}", title_substr);
        match title_substr {
            Some(substr) => self.tabs_titled(Some(&|title: &str| title.contains(substr))),
            None => self.tabs_titled(None),
        }
    }

    /// The tabs whose tab title (set via `wezterm cli set-tab-title`), else
    /// whose pane title (the running process name), `matches` accepts; every
    /// tab without `matches`.
    fn tabs_titled(
        &self,
        matches: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<Vec<WindowId>, MuxError> {
        let entities_json = self.list_all_entities()?;
        let entities = entities_json
            .as_array()
            .ok_or_else(|| MuxError::Other("Expected JSON array from wezterm list".to_string()))?;

        let mut result = Vec::new();
        // Deduplicate by tab_id (not window_id).  The flat list from
        // `wezterm cli list` has one entry per *pane*, so multiple panes in the
        // same tab would otherwise produce duplicate tab IDs.
        let mut seen_tabs = std::collections::HashSet::new();

        for entity in entities {
            if let Some(tab_id) = entity.get("tab_id").and_then(|id| id.as_u64()) {
                let tab_id_str = tab_id.to_string();

                if !seen_tabs.insert(tab_id_str.clone()) {
                    continue;
                }

                let Some(matches) = matches else {
                    result.push(tab_id_str);
                    continue;
                };
                // Check tab_title first, then fall back to the pane title.
                let tab_title_matches =
                    entity.get("tab_title").and_then(|t| t.as_str()).is_some_and(matches);
                let pane_title_matches = !tab_title_matches
                    && entity.get("title").and_then(|t| t.as_str()).is_some_and(matches);
                if tab_title_matches || pane_title_matches {
                    result.push(tab_id_str);
                }
            }
        }

        debug!("Found {} WezTerm tabs", result.len());
        info!(
            "Successfully listed WezTerm tabs: found {} entries",
            result.len()
        );
        Ok(result)
    }

    /// Open a new tab in WezTerm (corresponds to Multiplexer "window")
    #[instrument(skip(self))]
    pub fn open_tab(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        let title = opts.title.unwrap_or("ah-session");
        info!("Opening WezTerm tab with title: {}", title);

        let mut cmd = wezterm_command();
        cmd.arg("cli").arg("--prefer-mux").arg("spawn");

        if let Some(cwd) = opts.cwd {
            debug!("Setting working directory: {}", cwd.display());
            cmd.arg("--cwd").arg(cwd);
        }

        debug!("Executing: {}", sanitize_command_for_logging(&cmd));
        let output = cmd.reliable_output().map_err(|e| {
            error!("Failed to spawn WezTerm tab: {}", e);
            MuxError::Other(format!("Failed to spawn wezterm tab: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            error!(
                "WezTerm spawn failed - stderr: {}, stdout: {}",
                stderr, stdout
            );
            return Err(MuxError::CommandFailed(format!(
                "wezterm spawn failed: stderr={}, stdout={}",
                stderr, stdout
            )));
        }

        let stdout_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
        debug!("WezTerm spawn stdout: '{}'", stdout_str);

        // WezTerm spawn command returns just the pane ID as a plain number
        // For window operations, we use the pane ID as the window identifier
        let window_id = stdout_str;

        debug!("WezTerm tab created with ID: {}", window_id);

        // Set the tab title using WezTerm CLI
        if let Err(e) = self.set_tab_title(&window_id, title) {
            warn!("Failed to set tab title to '{}': {}", title, e);
        }

        // Execute init command if provided
        if let Some(init_cmd) = opts.init_command {
            debug!("Executing init command: {}", init_cmd);
            if let Err(e) = self.run_command(&window_id, init_cmd, &CommandOptions::default()) {
                warn!("Failed to execute init command '{}': {}", init_cmd, e);
            }
        }

        // Focus the window if requested
        if opts.focus {
            if let Err(e) = self.focus_window(&window_id) {
                warn!("Failed to focus newly created tab: {}", e);
            }
        }

        info!("Successfully opened WezTerm tab with ID: {}", window_id);
        Ok(window_id)
    }

    /// Check if WezTerm is installed and available
    fn check_version() -> Result<String, MuxError> {
        let mut probe = wezterm_command();
        probe.arg("--version");
        let version_output = crate::utils::probe_output(probe).ok_or_else(|| {
            debug!("wezterm --version did not answer");
            MuxError::NotAvailable("wezterm")
        })?;

        if !version_output.status.success() {
            debug!("WezTerm is not available");
            return Err(MuxError::NotAvailable("wezterm"));
        }

        let version = String::from_utf8_lossy(&version_output.stdout).trim().to_string();
        debug!("WezTerm version detected: {}", version);
        Ok(version)
    }
}

impl Multiplexer for WezTermMultiplexer {
    fn id(&self) -> &'static str {
        "wezterm"
    }

    #[instrument(skip(self))]
    fn is_available(&self) -> bool {
        debug!("Checking if WezTerm is available");

        // Test both version command and CLI connectivity
        let version_ok = Self::check_version().is_ok();
        let cli_ok = if version_ok {
            Self::test_cli_connectivity().is_ok()
        } else {
            false
        };

        let available = version_ok && cli_ok;

        if available {
            debug!("WezTerm is available and CLI is responsive");
        } else {
            debug!("WezTerm is not available or CLI is not responsive");
        }

        available
    }

    fn version(&self) -> Option<String> {
        // Use the existing check_version method which already parses the version
        // Output is like "wezterm 20230712-072601-f4abf8fd"
        Self::check_version().ok().and_then(|v| {
            // Extract just the version part (first token after "wezterm")
            v.split_whitespace().nth(1).map(|s| s.to_string())
        })
    }

    #[instrument(skip(self))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        // Multiplexer "window" corresponds to WezTerm "tab"
        self.open_tab(opts)
    }

    // A span's fields are repeated on every event inside it, at the span's
    // level (INFO): `opts` is recorded through its `Debug`, which names the
    // pane environment's variables but never renders a value, and the
    // command a pane runs is left out (only whether there is one).
    #[instrument(skip(self, initial_cmd), fields(has_initial_cmd = initial_cmd.is_some()))]
    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        info!("Splitting WezTerm pane in direction: {:?}", dir);

        let mut cmd = wezterm_command();
        cmd.arg("cli").arg("--prefer-mux").arg("split-pane");

        // Set split direction (WezTerm uses different terminology than our enum)
        match dir {
            SplitDirection::Horizontal => {
                cmd.arg("--bottom"); // Horizontal split creates bottom pane
            }
            SplitDirection::Vertical => {
                cmd.arg("--right"); // Vertical split creates right pane
            }
            SplitDirection::Auto => {
                cmd.arg("--bottom"); // Fall back to horizontal split for now
            }
        }

        // Set percentage if provided
        if let Some(pct) = percent {
            debug!("Setting split percentage: {}%", pct);
            cmd.arg("--percent").arg(pct.to_string());
        }

        // Target specific pane if provided
        if let Some(pane_id) = target {
            debug!("Targeting pane: {}", pane_id);
            cmd.arg("--pane-id").arg(pane_id);
        }

        // Set working directory if provided
        if let Some(cwd) = opts.cwd {
            debug!("Setting working directory: {}", cwd.display());
            cmd.arg("--cwd").arg(cwd);
        }

        // The new pane runs its launcher, which carries the environment and
        // execs the pane's program as an argv, never a shell string built
        // here (see `split_pane_launcher`): only the launcher's path is on
        // the command line (and in the log).
        let launcher = split_pane_launcher(opts.env, initial_cmd)?;
        cmd.arg("--").args(launcher.os_argv());
        debug!(
            pane_env = ?opts.env.map(RedactedEnv),
            "Executing: {}",
            sanitize_command_for_logging(&cmd)
        );

        // Dropping the launcher on an error path below removes it.
        let output = cmd.reliable_output().map_err(|e| {
            error!("Failed to split WezTerm pane: {}", e);
            MuxError::Other(format!("Failed to split wezterm pane: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("WezTerm split-pane failed: {}", stderr);
            return Err(MuxError::CommandFailed(format!(
                "wezterm split-pane failed: {}",
                stderr
            )));
        }
        // The mux server started the pane: leave the launcher to it.
        launcher.hand_over();

        // WezTerm split-pane command returns just the pane ID as a plain number
        let stdout_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
        debug!("WezTerm split-pane stdout: '{}'", stdout_str);
        let pane_id = stdout_str;

        info!("WezTerm pane split successful, pane ID: {}", pane_id);
        Ok(pane_id)
    }

    // The command is left out of the span (only its length), as in `split_pane`.
    #[instrument(skip(self, cmd), fields(cmd_bytes = cmd.len()))]
    fn run_command(
        &self,
        pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        info!("Running command in WezTerm pane: {}", pane);
        debug!("Running command in WezTerm pane '{}': {}", pane, cmd);

        // Send command text first: typed, so made printable ASCII only
        // (no key in the data reaches the shell's line editor), after `--`
        // so a line that starts with `-` is text, not an option.
        let typed = crate::utils::typed_command_line(cmd)?;
        let mut command = wezterm_command();
        command
            .arg("cli")
            .arg("--prefer-mux")
            .arg("send-text")
            .arg("--no-paste") // Use simulated typing for compatibility
            .arg("--pane-id")
            .arg(pane)
            .arg("--")
            .arg(&typed);

        // Not `{:?}`: a `Command`'s `Debug` also prints the environment it
        // sets for the child.
        debug!(
            "Sending command text: {}",
            sanitize_command_for_logging(&command)
        );
        let output = command.reliable_output().map_err(|e| {
            error!("Failed to send command to WezTerm pane '{}': {}", pane, e);
            MuxError::Other(format!("Failed to send command to wezterm: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("WezTerm send-text failed for pane '{}': {}", pane, stderr);
            return Err(MuxError::CommandFailed(format!(
                "wezterm send-text failed: {}",
                stderr
            )));
        }

        // Send carriage return separately as per spec
        let mut enter_command = wezterm_command();
        enter_command
            .arg("cli")
            .arg("--prefer-mux")
            .arg("send-text")
            .arg("--pane-id")
            .arg(pane)
            .arg("\r");

        let enter_output = enter_command.reliable_output().map_err(|e| {
            error!(
                "Failed to send carriage return to WezTerm pane '{}': {}",
                pane, e
            );
            MuxError::Other(format!("Failed to send carriage return to wezterm: {}", e))
        })?;

        if !enter_output.status.success() {
            let stderr = String::from_utf8_lossy(&enter_output.stderr);
            warn!(
                "WezTerm carriage return failed for pane '{}': {}",
                pane, stderr
            );
        }

        debug!("Command executed in WezTerm pane '{}'", pane);
        info!("Successfully ran command in WezTerm pane: {}", pane);
        Ok(())
    }

    // The text is left out of the span (only its length), as in `run_command`.
    #[instrument(skip(self, text), fields(text_bytes = text.len()))]
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        info!("Sending text to WezTerm pane: {}", pane);
        debug!("Sending text to WezTerm pane '{}': {}", pane, text);

        let mut command = wezterm_command();
        command
            .arg("cli")
            .arg("--prefer-mux")
            .arg("send-text")
            .arg("--no-paste") // Use simulated typing for better compatibility
            .arg("--pane-id")
            .arg(pane)
            .arg(text);

        debug!("Executing: {}", sanitize_command_for_logging(&command));
        let output = command.reliable_output().map_err(|e| {
            error!("Failed to send text to WezTerm pane '{}': {}", pane, e);
            MuxError::Other(format!("Failed to send text to wezterm: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!("WezTerm send-text failed for pane '{}': {}", pane, stderr);
            return Err(MuxError::CommandFailed(format!(
                "wezterm send-text failed: {}",
                stderr
            )));
        }

        debug!("Text sent to WezTerm pane '{}'", pane);
        info!("Successfully sent text to WezTerm pane: {}", pane);
        Ok(())
    }

    #[instrument(skip(self))]
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        // Multiplexer "window" corresponds to WezTerm "tab"
        self.focus_tab(window)
    }

    #[instrument(skip(self))]
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        info!("Focusing WezTerm pane: {}", pane);
        debug!("Focusing WezTerm pane: {}", pane);

        let output = wezterm_command()
            .arg("cli")
            .arg("--prefer-mux")
            .arg("activate-pane")
            .arg("--pane-id")
            .arg(pane)
            .reliable_output()
            .map_err(|e| {
                error!("Failed to activate WezTerm pane '{}': {}", pane, e);
                MuxError::Other(format!("Failed to activate wezterm pane: {}", e))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(
                "WezTerm activate-pane failed for pane '{}': {}",
                pane, stderr
            );
            return Err(MuxError::CommandFailed(format!(
                "wezterm activate-pane failed: {}",
                stderr
            )));
        }

        debug!("WezTerm pane '{}' focused", pane);
        info!("Successfully focused WezTerm pane: {}", pane);
        Ok(())
    }

    #[instrument(skip(self))]
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        // Multiplexer "windows" correspond to WezTerm "tabs"
        self.list_tabs(title_substr)
    }

    /// The tabs whose tab title (else pane title) is exactly `title`.
    fn list_windows_titled(&self, title: &str) -> Result<Vec<WindowId>, MuxError> {
        self.tabs_titled(Some(&|listed: &str| listed == title))
    }

    #[instrument(skip(self))]
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // Multiplexer "window" corresponds to WezTerm "tab".
        // The `window` parameter is a tab_id (as returned by `list_tabs`/`list_windows`
        // and `find_tab_for_pane_id`).  We filter the flat entity list by `tab_id`.
        info!(
            "Listing WezTerm panes for tab (Multiplexer window): {}",
            window
        );

        let entities_json = self.list_all_entities()?;
        let entities = entities_json
            .as_array()
            .ok_or_else(|| MuxError::Other("Expected JSON array from wezterm list".to_string()))?;

        let mut result = Vec::new();
        let tab_id_num = window.parse::<u64>().ok();

        for entity in entities {
            // Filter by tab_id (the Multiplexer "window" = WezTerm "tab").
            let tab_matches = if let Some(target_tab) = tab_id_num {
                entity.get("tab_id").and_then(|t| t.as_u64()) == Some(target_tab)
            } else {
                true // If window ID is not numeric, include panes from all tabs
            };

            if !tab_matches {
                continue;
            }

            // The flat structure from `wezterm cli list` has pane_id at the top level.
            if let Some(pane_id) = entity.get("pane_id").and_then(|id| id.as_u64()) {
                result.push(pane_id.to_string());
            }
        }

        debug!(
            "Found {} WezTerm panes for tab (Multiplexer window) '{}'",
            result.len(),
            window
        );
        info!(
            "Successfully listed WezTerm panes for tab (Multiplexer window) '{}': found {} panes",
            window,
            result.len()
        );
        Ok(result)
    }

    #[instrument(skip(self))]
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        info!("Getting current WezTerm pane");

        // WezTerm sets the WEZTERM_PANE environment variable with the current pane ID
        if let Ok(pane_id) = std::env::var("WEZTERM_PANE") {
            debug!(
                "Found current WezTerm pane from WEZTERM_PANE env var: {}",
                pane_id
            );
            info!("Successfully retrieved current WezTerm pane: {}", pane_id);
            Ok(Some(pane_id))
        } else {
            debug!("WEZTERM_PANE environment variable not set");
            Ok(None)
        }
    }

    #[instrument(skip(self))]
    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        info!("Getting current WezTerm window (tab)");

        // Get the current pane first
        let pane_id = match self.current_pane()? {
            Some(id) => id,
            None => {
                debug!("No current pane found, cannot determine current window");
                return Ok(None);
            }
        };

        // Find the tab (Multiplexer "window") that contains this pane
        match self.find_tab_for_pane_id(&pane_id) {
            Ok(tab_id) => {
                debug!("Found current WezTerm tab (window): {}", tab_id);
                info!("Successfully retrieved current WezTerm window: {}", tab_id);
                Ok(Some(tab_id))
            }
            Err(e) => {
                warn!("Failed to find tab for current pane '{}': {}", pane_id, e);
                Ok(None)
            }
        }
    }
}

impl TestMultiplexer for WezTermMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::thread;
        use std::time::Duration;

        // Check if wezterm is available
        let mut probe = wezterm_command();
        probe.arg("--version");
        let version_check = crate::utils::probe_output(probe)?;
        if !version_check.status.success() {
            return None;
        }

        // `wezterm cli --prefer-mux list` may itself auto-start a mux server.
        // Only issue that probe when this process namespace already contains
        // server evidence; probing an empty namespace and immediately starting
        // another server races the auto-started process for the singleton pid
        // lock.
        let socket_path = resolve_wezterm_socket_path();
        let runtime_dir = resolve_wezterm_process_runtime_dir();
        let server_may_be_running = socket_path
            .as_deref()
            .is_some_and(|socket| std::path::Path::new(socket).exists())
            || runtime_dir
                .as_deref()
                .is_some_and(|runtime| runtime.join("wezterm").join("pid").exists());
        let already_running = server_may_be_running
            && wezterm_command()
                .args(["cli", "--prefer-mux", "list"])
                .reliable_output()
                .ok()
                .is_some_and(|o| o.status.success());

        if !already_running {
            // For headless testing (e.g., in Xvfb), start the mux server in daemon mode.
            // This allows us to test WezTerm functionality without requiring a GUI window.
            // We intentionally inherit `WEZTERM_UNIX_SOCKET` from the current
            // env so our per-test socket isolation (set by `setup_test_wezterm`)
            // is preserved.  Without this, --daemonize would bind to WezTerm's
            // default socket and we'd lose isolation.
            let mut daemon_cmd = wezterm_mux_server_command();
            if let Some(socket_path) = socket_path.as_deref() {
                // WEZTERM_UNIX_SOCKET selects the client endpoint but the mux
                // server still binds its configured unix domain (normally
                // `$XDG_RUNTIME_DIR/wezterm/sock`). Point both sides at the
                // same per-process socket explicitly.
                let unix_domain = format!(
                    "unix_domains = {{ {{ name = 't', socket_path = '{}' }} }}",
                    socket_path
                );
                daemon_cmd.args(["--config", &unix_domain]);
            }
            daemon_cmd.arg("--daemonize");
            let daemon_result = daemon_cmd.spawn();

            if daemon_result.is_err() {
                return None;
            }

            // Verify CLI connectivity with enough headroom for a saturated
            // workspace-wide test run. A fixed sleep can be both too short on
            // a loaded host and unnecessarily long when the server starts
            // immediately.
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let mut ready = false;
            while std::time::Instant::now() < deadline {
                let list_check =
                    wezterm_command().args(["cli", "--prefer-mux", "list"]).reliable_output().ok();
                if list_check.is_some_and(|o| o.status.success()) {
                    ready = true;
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }

            if !ready {
                return None;
            }
        }

        // In headless mode (mux-server only, no GUI) the wezterm CLI commands
        // (`spawn`, `split-pane`, …) require $WEZTERM_PANE so they know which
        // window context to operate on.  Query the initial pane from the running
        // mux-server and propagate it as an environment variable.
        let pane_id_output = wezterm_command()
            .args(["cli", "--prefer-mux", "list", "--format", "json"])
            .reliable_output()
            .ok();

        let mut env_vars = Vec::new();
        if let Some(output) = pane_id_output {
            if output.status.success() {
                if let Ok(json_str) = String::from_utf8(output.stdout) {
                    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&json_str) {
                        if let Some(first) = json.as_array().and_then(|a| a.first()) {
                            if let Some(pid) = first.get("pane_id").and_then(|v| v.as_u64()) {
                                env_vars.push(("WEZTERM_PANE".to_string(), pid.to_string()));
                            }
                        }
                    }
                }
            }
        }

        Some((name.to_string(), env_vars))
    }

    fn stop_session(session_id: &str) {
        // Try to list all panes and kill them
        if let Ok(output) = wezterm_command()
            .args(["cli", "--prefer-mux", "list", "--format", "json"])
            .reliable_output()
        {
            if let Ok(json_str) = String::from_utf8(output.stdout) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&json_str) {
                    if let Some(windows) = json.as_array() {
                        for window in windows {
                            if let Some(workspace) =
                                window.get("workspace").and_then(|w| w.as_str())
                            {
                                if workspace == session_id {
                                    // Kill this window
                                    if let Some(window_id) =
                                        window.get("window_id").and_then(|w| w.as_u64())
                                    {
                                        let _ = wezterm_command()
                                            .args([
                                                "cli",
                                                "kill-window",
                                                "--window-id",
                                                &window_id.to_string(),
                                            ])
                                            .reliable_output();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Give it a moment to clean up
        std::thread::sleep(std::time::Duration::from_millis(500));

        // Intentionally do NOT pkill -f wezterm-mux-server here. The session's
        // own windows have already been killed above, so this server has no
        // outstanding test state, and a global pkill would also tear down any
        // wezterm-mux-server the user had running outside of tests (and any
        // mux-server a parallel test in another group started for itself).
        // Leaving the daemon idle between tests is cheap; the next test that
        // needs it will reuse it via the `already_running` short-circuit.
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::detection::is_in_wezterm;
    use ci_skip_tracker::skip_in_ci;
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    /// Attempt to ensure a minimum RLIMIT_NOFILE for wezterm-heavy tests.
    fn ensure_fd_limit(min: u64) -> bool {
        #[cfg(unix)]
        unsafe {
            let mut limits = std::mem::zeroed::<libc::rlimit>();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) != 0 {
                return false;
            }

            if limits.rlim_cur >= min {
                return true;
            }

            let target = std::cmp::min(min, limits.rlim_max);
            let new_limits = libc::rlimit {
                rlim_cur: target,
                rlim_max: limits.rlim_max,
            };

            if libc::setrlimit(libc::RLIMIT_NOFILE, &new_limits) != 0 {
                return false;
            }

            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) != 0 {
                return false;
            }

            limits.rlim_cur >= min
        }

        #[cfg(not(unix))]
        {
            let _ = min;
            true
        }
    }

    /// Prepare wezterm environment and resource limits.
    ///
    /// On Linux, panics if the environment cannot be set up (wezterm binary
    /// missing, DISPLAY not set, or fd limit too low). On other platforms,
    /// returns `false` to allow graceful skipping.
    fn ensure_wezterm_ready() -> bool {
        const MIN_NOFILE: u64 = 4096;

        if !ensure_fd_limit(MIN_NOFILE) {
            #[cfg(target_os = "linux")]
            panic!(
                "Unable to raise RLIMIT_NOFILE to at least {MIN_NOFILE}. \
                 WezTerm requires sufficient file descriptors."
            );
            #[cfg(not(target_os = "linux"))]
            {
                eprintln!(
                    "Skipping wezterm test: unable to raise RLIMIT_NOFILE to at least {MIN_NOFILE}"
                );
                return false;
            }
        }

        if let Err(err) = setup_test_wezterm() {
            #[cfg(target_os = "linux")]
            panic!(
                "WezTerm test setup failed on Linux: {err}. \
                 Ensure wezterm is installed and DISPLAY is set \
                 (tests run under Xvfb via just test-rust)."
            );
            #[cfg(not(target_os = "linux"))]
            {
                eprintln!("Skipping wezterm test: {err}");
                return false;
            }
        }

        true
    }

    /// Per-process state guarding the private wezterm-mux-server we spawn for
    /// the `host-interactive-e2e` test group. Each nextest test is its own
    /// process invocation, so a per-process server is per-test isolation.
    static TEST_WEZTERM_GUARD: std::sync::Mutex<Option<TestWezTermGuard>> =
        std::sync::Mutex::new(None);
    static TEST_WEZTERM_ATEXIT: std::sync::Once = std::sync::Once::new();

    /// Owns the spawned `wezterm-mux-server` child and its socket path.  Drop
    /// kills the child by PID and removes the socket so panicking tests do not
    /// leak daemons.  We do NOT global `pkill -f wezterm-mux-server` — that
    /// would also tear down the user's own server and any parallel test's
    /// server.
    struct TestWezTermGuard {
        child: Option<std::process::Child>,
        socket_path: String,
        socket_dir: Option<String>,
    }

    impl Drop for TestWezTermGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while std::time::Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                        Err(_) => break,
                    }
                }
            }
            let _ = std::fs::remove_file(&self.socket_path);
            if let Some(dir) = self.socket_dir.take() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    extern "C" fn cleanup_test_wezterm_at_exit() {
        let _ = std::panic::catch_unwind(|| {
            if let Ok(mut guard_slot) = TEST_WEZTERM_GUARD.lock() {
                let _ = guard_slot.take();
            }
        });
    }

    fn register_test_wezterm_atexit() {
        TEST_WEZTERM_ATEXIT.call_once(|| unsafe {
            libc::atexit(cleanup_test_wezterm_at_exit);
        });
    }

    fn test_wezterm_socket_dir() -> String {
        // Prefer the harness's per-run temp root: it is chosen to keep AF_UNIX
        // paths under the 108-byte limit, whereas `<worktree>/target/...` is
        // as long as the checkout path (a persistent CI runner's checkout
        // alone is 60 bytes, which put `srv.sock` past the limit).
        if let Ok(root) = std::env::var("AH_TEST_TMPDIR") {
            return std::path::PathBuf::from(root)
                .join("wezterm")
                .join(format!("wt-{}", std::process::id()))
                .to_string_lossy()
                .into_owned();
        }
        if let Ok(root) = std::env::var("AH_TEST_WORKTREE_ROOT") {
            return std::path::PathBuf::from(root)
                .join("target")
                .join("test-runtime")
                .join("wezterm")
                .join(format!("wt-{}", std::process::id()))
                .to_string_lossy()
                .into_owned();
        }

        format!("/tmp/wt-{}", std::process::id())
    }

    /// Prepare a WezTerm environment for integration tests.
    ///
    /// Each test process gets its own `wezterm-mux-server` running on a
    /// process-local Unix socket under `/tmp/wt-<pid>/srv.sock`. The socket path
    /// is exported as `WEZTERM_UNIX_SOCKET` (and our own
    /// `WEZTERM_TEST_UNIX_SOCKET`) so every subsequent `wezterm cli` call —
    /// and therefore every multiplexer test — speaks to the private daemon
    /// instead of the user's running mux-server.
    ///
    /// On panic the [`TestWezTermGuard`] held in `TEST_WEZTERM_GUARD` runs
    /// during process unwind / atexit and kills the child by PID.
    fn setup_test_wezterm() -> Result<(), anyhow::Error> {
        // If we're actually inside a WezTerm pane, don't touch anything.
        if is_in_wezterm() {
            return Ok(());
        }

        // Ensure wezterm binary exists.
        WezTermMultiplexer::check_version()
            .map_err(|_| anyhow::anyhow!("wezterm not available in PATH"))?;

        // Set up the per-process socket BEFORE any wezterm call so all
        // subsequent `wezterm cli` invocations target our private daemon.
        let mut guard_slot = TEST_WEZTERM_GUARD
            .lock()
            .map_err(|e| anyhow::anyhow!("test-wezterm guard poisoned: {e}"))?;

        if guard_slot.is_none() {
            // wezterm-mux-server refuses to bind under any directory that is
            // group/world-writable.  `/tmp` is 1777 on most systems and trips
            // that check, so put the socket inside a per-process 0o700 dir.
            register_test_wezterm_atexit();

            let socket_dir = test_wezterm_socket_dir();
            let _ = std::fs::remove_dir_all(&socket_dir);
            std::fs::create_dir_all(&socket_dir)
                .map_err(|e| anyhow::anyhow!("create wezterm socket dir {socket_dir}: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| anyhow::anyhow!("chmod 700 {socket_dir}: {e}"))?;
            }
            let socket_path = format!("{socket_dir}/srv.sock");

            // Export both the upstream env var (consumed by `wezterm cli` and
            // `wezterm-mux-server`) and our test-specific override that
            // `resolve_wezterm_socket_path()` checks first.
            unsafe {
                std::env::set_var("WEZTERM_UNIX_SOCKET", &socket_path);
                std::env::set_var("WEZTERM_TEST_UNIX_SOCKET", &socket_path);
                std::env::set_var("WEZTERM_TEST_RUNTIME_DIR", &socket_dir);
            }

            // Spawn our own mux-server bound to the per-process socket.  We
            // intentionally do NOT use `--daemonize` because the daemon
            // double-fork would detach the PID we need to kill on Drop.  The
            // child runs for the lifetime of the test process; nextest tears
            // it down via the Drop guard, panic or success.
            let unix_domain = format!(
                "unix_domains = {{ {{ name = 't', socket_path = '{}' }} }}",
                socket_path
            );
            let log_path = private_runtime_test_log_path("test_mux_server");
            let log = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&log_path)
                .map_err(|e| {
                    anyhow::anyhow!("create wezterm mux log {}: {e}", log_path.display())
                })?;
            eprintln!("WezTerm test mux log: {}", log_path.display());
            let mut spawn_cmd = wezterm_mux_server_command();
            spawn_cmd
                .arg("--config")
                .arg(&unix_domain)
                .stdout(log.try_clone().map_err(|e| {
                    anyhow::anyhow!("clone wezterm mux log {}: {e}", log_path.display())
                })?)
                .stderr(log);
            let mut child = spawn_cmd.spawn().map_err(|e| {
                anyhow::anyhow!(
                    "failed to spawn wezterm-mux-server: {e}; log={}",
                    log_path.display()
                )
            })?;

            // Wait for the socket to become responsive.  Bound deadline keeps
            // a misconfigured environment from hanging the test indefinitely.
            // 30 s gives the `wezterm-mux-server` headroom under the
            // workspace-wide `just test-rust` parallel-compile load (the
            // daemon is competing with hundreds of cargo+linker processes
            // for CPU and the prior 10 s window left no margin).
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let mut ready = false;
            let mut exit_status = None;
            while std::time::Instant::now() < deadline {
                if let Some(status) = child
                    .try_wait()
                    .map_err(|e| anyhow::anyhow!("query wezterm-mux-server status: {e}"))?
                {
                    exit_status = Some(status);
                    break;
                }
                if std::path::Path::new(&socket_path).exists() {
                    let probe = wezterm_command()
                        .args(["cli", "--prefer-mux", "list"])
                        .reliable_output()
                        .ok();
                    if probe.is_some_and(|o| o.status.success()) {
                        ready = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }

            if !ready {
                // Tear down the half-started child so we don't leak it.
                drop(TestWezTermGuard {
                    child: Some(child),
                    socket_path: socket_path.clone(),
                    socket_dir: Some(socket_dir.clone()),
                });
                return Err(anyhow::anyhow!(
                    "wezterm-mux-server did not become ready on {} within 30s; status={:?}; log={} ({} bytes)",
                    socket_path,
                    exit_status,
                    log_path.display(),
                    std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default(),
                ));
            }

            *guard_slot = Some(TestWezTermGuard {
                child: Some(child),
                socket_path,
                socket_dir: Some(socket_dir),
            });
        }
        drop(guard_slot);

        // Set WEZTERM_PANE env for cases when test runs outside of wezterm.
        // Query the mux-server for the actual active pane ID.
        if !crate::detection::is_in_wezterm() {
            let pane_id = wezterm_command()
                .args(["cli", "list", "--format", "json"])
                .reliable_output()
                .ok()
                .and_then(|output| {
                    if output.status.success() {
                        let json: serde_json::Value =
                            serde_json::from_slice(&output.stdout).ok()?;
                        json.as_array()?.first()?.get("pane_id")?.as_u64().map(|id| id.to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "0".to_string());
            unsafe {
                std::env::set_var("WEZTERM_PANE", &pane_id);
            }
        }

        Ok(())
    }

    fn private_runtime_test_log_path(test_name: &str) -> std::path::PathBuf {
        let root = std::env::var_os("AH_TEST_WORKTREE_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let log_dir = root.join("target").join("test-logs").join("ah-mux").join("wezterm");
        std::fs::create_dir_all(&log_dir)
            .unwrap_or_else(|err| panic!("failed to create {}: {err}", log_dir.display()));
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow Unix epoch")
            .as_nanos();
        log_dir.join(format!("{test_name}-{}-{nonce}.log", std::process::id()))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn transient_mux_connection_errors_are_retryable() {
        let log_path = private_runtime_test_log_path("transient_mux_connection_errors");
        std::fs::write(
            &log_path,
            "verifying retry classification for saturated mux socket failures\n",
        )
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", log_path.display()));

        assert!(is_transient_mux_connection_failure(
            "after spawning server failed to connect: Connection refused"
        ));
        assert!(is_transient_mux_connection_failure(
            "failed to connect to private socket"
        ));
        assert!(!is_transient_mux_connection_failure(
            "invalid json in configuration"
        ));
    }

    #[cfg(target_os = "linux")]
    fn private_mux_server_ready(socket: &str, runtime_dir: &str, log: &mut std::fs::File) -> bool {
        use std::io::Write;

        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut last_status = String::from("socket not created");
        while std::time::Instant::now() < deadline {
            if Path::new(socket).exists() {
                let mut probe = Command::new("wezterm");
                configure_wezterm_child_environment(&mut probe, Some(socket), Some(runtime_dir));
                match probe.args(["cli", "--prefer-mux", "list"]).reliable_output() {
                    Ok(output) if output.status.success() => {
                        let _ = writeln!(log, "ready: socket={socket} runtime={runtime_dir}");
                        return true;
                    }
                    Ok(output) => {
                        last_status = format!(
                            "status={} stderr={}",
                            output.status,
                            String::from_utf8_lossy(&output.stderr).trim()
                        );
                    }
                    Err(err) => last_status = format!("probe error: {err}"),
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = writeln!(
            log,
            "not-ready: socket={socket} runtime={runtime_dir} last={last_status}"
        );
        false
    }

    /// WezTerm's socket override alone does not isolate its singleton pid lock.
    /// Two real servers must remain live concurrently when each child receives
    /// its own XDG runtime namespace.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn private_runtime_dirs_allow_concurrent_mux_servers() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let log_path =
            private_runtime_test_log_path("private_runtime_dirs_allow_concurrent_mux_servers");
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&log_path)
            .unwrap_or_else(|err| panic!("failed to create {}: {err}", log_path.display()));
        writeln!(
            log,
            "starting concurrent WezTerm runtime isolation regression"
        )
        .expect("write regression log header");
        let version = Command::new("wezterm-mux-server")
            .arg("--version")
            .reliable_output()
            .unwrap_or_else(|err| {
                panic!(
                    "wezterm-mux-server must be available: {err}; log={}",
                    log_path.display()
                )
            });
        assert!(
            version.status.success(),
            "wezterm-mux-server --version failed with {}; log={}",
            version.status,
            log_path.display()
        );

        let temp = tempfile::tempdir().expect("create concurrent WezTerm runtime root");
        let first_runtime = temp.path().join("first");
        let second_runtime = temp.path().join("second");
        for runtime in [&first_runtime, &second_runtime] {
            std::fs::create_dir(runtime).unwrap_or_else(|err| {
                panic!(
                    "failed to create {}: {err}; log={}",
                    runtime.display(),
                    log_path.display()
                )
            });
            std::fs::set_permissions(runtime, std::fs::Permissions::from_mode(0o700))
                .unwrap_or_else(|err| {
                    panic!(
                        "failed to chmod {}: {err}; log={}",
                        runtime.display(),
                        log_path.display()
                    )
                });
        }
        let first_socket = first_runtime.join("srv.sock").to_string_lossy().into_owned();
        let second_socket = second_runtime.join("srv.sock").to_string_lossy().into_owned();

        let spawn_server = |socket: &str, runtime: &Path, output_log: &std::fs::File| {
            let unix_domain = format!(
                "unix_domains = {{ {{ name = 't', socket_path = '{}' }} }}",
                socket
            );
            let mut command = Command::new("wezterm-mux-server");
            configure_wezterm_child_environment(&mut command, Some(socket), runtime.to_str());
            command
                .arg("--config")
                .arg(unix_domain)
                .stdout(output_log.try_clone().expect("clone WezTerm regression stdout log"))
                .stderr(output_log.try_clone().expect("clone WezTerm regression stderr log"))
                .spawn()
                .unwrap_or_else(|err| {
                    panic!(
                        "failed to spawn WezTerm mux server for {socket}: {err}; log={}",
                        log_path.display()
                    )
                })
        };

        let first_child = spawn_server(&first_socket, &first_runtime, &log);
        let _first_guard = TestWezTermGuard {
            child: Some(first_child),
            socket_path: first_socket.clone(),
            socket_dir: None,
        };
        let first_runtime_text = first_runtime.to_string_lossy();
        assert!(
            private_mux_server_ready(&first_socket, &first_runtime_text, &mut log),
            "first WezTerm mux server did not become ready; log={} ({} bytes)",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or_default()
        );

        let second_child = spawn_server(&second_socket, &second_runtime, &log);
        let _second_guard = TestWezTermGuard {
            child: Some(second_child),
            socket_path: second_socket.clone(),
            socket_dir: None,
        };
        let second_runtime_text = second_runtime.to_string_lossy();
        assert!(
            private_mux_server_ready(&second_socket, &second_runtime_text, &mut log),
            "second WezTerm mux server collided with the first; log={} ({} bytes)",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or_default()
        );
        assert!(
            private_mux_server_ready(&first_socket, &first_runtime_text, &mut log),
            "first WezTerm mux server stopped after the second started; log={} ({} bytes)",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or_default()
        );
        writeln!(log, "concurrent=true first_alive=true second_alive=true")
            .expect("write WezTerm regression result");
    }

    /// Clean up test panes after a test completes
    ///
    /// This helper function accepts a list of pane IDs created during a test
    /// and attempts to kill each one. Errors are logged as warnings rather than
    /// causing panics, since cleanup failures should not fail the test.
    ///
    /// # Arguments
    /// * `mux` - Reference to the WezTermMultiplexer instance
    /// * `pane_ids` - Slice of pane IDs to clean up
    ///
    /// # Example
    /// ```
    /// let mut created_panes = vec![];
    /// // ... create panes and add to created_panes ...
    /// cleanup_test_panes(&mux, &created_panes);
    /// ```
    fn cleanup_test_panes(mux: &WezTermMultiplexer, pane_ids: &[PaneId]) {
        if pane_ids.is_empty() {
            return;
        }

        tracing::debug!("Cleaning up {} test panes", pane_ids.len());

        for pane_id in pane_ids {
            match mux.kill_pane(pane_id) {
                Ok(()) => {
                    tracing::debug!("Successfully cleaned up pane: {}", pane_id);
                }
                Err(e) => {
                    // Log as warning rather than failing - the pane may have already been closed
                    tracing::warn!("Failed to clean up pane {}: {}", pane_id, e);
                }
            }
        }

        // Give WezTerm time to process the cleanup
        thread::sleep(Duration::from_millis(100));
        tracing::debug!("Cleanup complete");
    }

    /// Verifies that id() returns "wezterm" for the multiplexer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_wezterm_id() {
        // Only run this test if wezterm is available
        if let Ok(mux) = WezTermMultiplexer::new() {
            assert_eq!(mux.id(), "wezterm");
        }
    }

    /// Verifies CLI connectivity to running WezTerm instance.
    #[test]
    #[serial_test::serial(env)]
    fn test_cli_connectivity() {
        let _env = crate::test_env::EnvSnapshot::take();
        if !ensure_wezterm_ready() {
            return;
        }

        let result = WezTermMultiplexer::test_cli_connectivity();
        assert!(result.is_ok());
    }

    /// Verifies JSON response parsing from WezTerm CLI commands.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_json_response() {
        let valid_json = r#"[{"pane_id": 1, "window_id": 1, "tab_id": 1}]"#;
        let result = WezTermMultiplexer::parse_json_response(valid_json.as_bytes());
        assert!(result.is_ok());

        let invalid_json = "not json";
        let result = WezTermMultiplexer::parse_json_response(invalid_json.as_bytes());
        assert!(result.is_err());
    }

    /// Verifies finding tab ID for a given pane ID from mock data.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_tab_for_pane_id() {
        // Test with mock JSON response that simulates actual WezTerm CLI output
        // WezTerm returns a flat array where each object is a pane with top-level fields
        let mock_json = r#"[
            {
                "window_id": 1,
                "tab_id": 100,
                "pane_id": 1001,
                "workspace": "default",
                "title": "Test Pane 1"
            },
            {
                "window_id": 1,
                "tab_id": 100,
                "pane_id": 1002,
                "workspace": "default",
                "title": "Test Pane 2"
            },
            {
                "window_id": 1,
                "tab_id": 101,
                "pane_id": 1003,
                "workspace": "default",
                "title": "Test Pane 3"
            },
            {
                "window_id": 2,
                "tab_id": 200,
                "pane_id": 2001,
                "workspace": "default",
                "title": "Test Pane 4"
            }
        ]"#;

        // Create a mock multiplexer for testing
        if let Ok(mux) = WezTermMultiplexer::new() {
            // Parse the mock JSON
            let mock_entities = WezTermMultiplexer::parse_json_response(mock_json.as_bytes())
                .expect("Should parse mock JSON");

            // Test finding tab for different pane IDs
            let panes = mock_entities.as_array().unwrap();

            // Test each pane and verify it maps to the correct tab
            for pane_obj in panes {
                if let (Some(pane_id), Some(expected_tab_id)) = (
                    pane_obj.get("pane_id").and_then(|id| id.as_u64()),
                    pane_obj.get("tab_id").and_then(|id| id.as_u64()),
                ) {
                    // Verify the mapping: pane 1001 should be in tab 100, etc.
                    match pane_id {
                        1001 | 1002 => assert_eq!(expected_tab_id, 100),
                        1003 => assert_eq!(expected_tab_id, 101),
                        2001 => assert_eq!(expected_tab_id, 200),
                        _ => panic!("Unexpected pane_id: {}", pane_id),
                    }
                }
            }

            // The new find_tab_for_pane_id method exists and is callable
            // Actual testing would require a real WezTerm instance
            let _result = mux.find_tab_for_pane_id("1001");
        }
    }

    /// Verifies that list_all_entities method is callable.
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_all_entities() {
        if let Ok(mux) = WezTermMultiplexer::new() {
            // Verify that the new list_all_entities method exists and is callable
            // Actual testing would require a real WezTerm instance
            if mux.is_available() {
                let _result = mux.list_all_entities();
                // Method should be callable - actual functionality depends on WezTerm running
            }
        }
    }

    /// Verifies is_available() reports WezTerm availability correctly.
    #[test]
    #[serial_test::parallel(env)]
    #[serial_test::file_serial]
    fn test_wezterm_availability() {
        // Check if WezTerm is available
        if WezTermMultiplexer::check_version().is_ok() {
            let result = WezTermMultiplexer::new();
            if result.is_ok() {
                let mux = result.unwrap();
                assert!(mux.is_available());
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_start_wezterm_instance() {
        let _env = crate::test_env::EnvSnapshot::take();
        tracing::debug!("Testing start_test_wezterm function");
        if !ensure_wezterm_ready() {
            return;
        }
        tracing::debug!("start_test_wezterm succeeded");
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_tab_with_title_and_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let opts = WindowOptions {
            env: None,
            title: Some("wezterm-test-001"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&opts).expect("Should create window");
        // Verify the window ID is numeric
        assert!(window_id.parse::<u32>().is_ok());
        tracing::debug!(window_id, "Window created successfully");

        // Cleanup
        cleanup_test_panes(&mux, &[window_id]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_tab_with_focus() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_open_tab_with_focus in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let opts = WindowOptions {
            env: None,
            title: Some("wezterm-focus-test-002"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: true,
            init_command: None,
        };

        let window_id = mux.open_window(&opts).expect("Should create focused window");
        assert!(window_id.parse::<u32>().is_ok());

        // Give focus operation time to complete
        thread::sleep(Duration::from_millis(200));

        // Verify the pane was created by checking it exists in the mux-server.
        // Note: open_window returns a pane_id (from wezterm cli spawn), while
        // WEZTERM_PANE is set during setup to the initial pane — they won't match.
        let all_windows = mux.list_windows(None).expect("Should list windows");
        let mut found = false;
        for win in &all_windows {
            if let Ok(panes) = mux.list_panes(win) {
                if panes.contains(&window_id) {
                    found = true;
                    break;
                }
            }
        }
        assert!(
            found,
            "Newly created pane {} should appear in some window's pane list",
            window_id
        );
        tracing::debug!(window_id, "Focused window created successfully");

        // Cleanup
        cleanup_test_panes(&mux, &[window_id]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_horizontal_vertical() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_split_pane_horizontal_vertical in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        // Create a window first
        let window_opts = WindowOptions {
            env: None,
            title: Some("split-test-003"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).expect("Should create window");

        // Test horizontal split
        let h_pane_id = mux
            .split_pane(
                Some(&window_id),
                Some(&window_id),
                SplitDirection::Horizontal,
                Some(60),
                &CommandOptions::default(),
                None,
            )
            .expect("Should create horizontal split");

        assert!(h_pane_id.parse::<u32>().is_ok());
        assert_ne!(h_pane_id, window_id);
        tracing::debug!(h_pane_id, "Horizontal split created");

        // Test vertical split
        let v_pane_id = mux
            .split_pane(
                Some(&window_id),
                Some(&h_pane_id),
                SplitDirection::Vertical,
                Some(50),
                &CommandOptions::default(),
                None,
            )
            .expect("Should create vertical split");

        assert!(v_pane_id.parse::<u32>().is_ok());
        assert_ne!(v_pane_id, h_pane_id);
        tracing::debug!(v_pane_id, "Vertical split created");

        // Cleanup
        cleanup_test_panes(&mux, &[window_id, h_pane_id, v_pane_id]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_with_initial_command() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_split_pane_with_initial_command in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let window_opts = WindowOptions {
            env: None,
            title: Some("split-cmd-test-004"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).expect("Should create window");

        // Split with initial command
        let pane_id = mux
            .split_pane(
                Some(&window_id),
                Some(&window_id),
                SplitDirection::Horizontal,
                None,
                &CommandOptions::default(),
                Some("echo 'test command' && sleep 1"),
            )
            .expect("Should create split with command");

        assert!(pane_id.parse::<u32>().is_ok(), "Pane ID should be numeric");
        assert_ne!(pane_id, window_id, "Split pane should have different ID");
        // Wait for command to complete
        thread::sleep(Duration::from_millis(1200));
        // Command executed successfully if pane was created - we can't directly
        // capture output, but the split_pane call would have failed if command failed immediately
        tracing::debug!(pane_id, "Split with command created and executed");

        // Cleanup
        cleanup_test_panes(&mux, &[window_id, pane_id]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_and_send_text() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_run_command_and_send_text in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let window_opts = WindowOptions {
            env: None,
            title: Some("cmd-text-test-005"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).expect("Should create window");

        // Test run_command
        mux.run_command(
            &window_id,
            "echo 'hello from wezterm'",
            &CommandOptions::default(),
        )
        .expect("run_command should succeed");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!("Command executed successfully");

        // Test send_text
        mux.send_text(&window_id, "test input").expect("send_text should succeed");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!("Text sent successfully");

        // Cleanup
        cleanup_test_panes(&mux, &[window_id]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_focus_window_and_pane() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_focus_window_and_pane in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        // Create two windows
        let window1_opts = WindowOptions {
            env: None,
            title: Some("focus-window1-006"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window2_opts = WindowOptions {
            env: None,
            title: Some("focus-window2-006"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let (window1, window2) = (
            mux.open_window(&window1_opts).expect("Should create window1"),
            mux.open_window(&window2_opts).expect("Should create window2"),
        );

        // Test focusing window1
        mux.focus_window(&window1).expect("Should focus window1");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!(window1, "Window 1 focused");

        // Test focusing window2
        mux.focus_window(&window2).expect("Should focus window2");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!(window2, "Window 2 focused");

        // Test focusing pane
        mux.focus_pane(&window1).expect("Should focus pane");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!(window1, "Pane focused");

        // Cleanup
        cleanup_test_panes(&mux, &[window1, window2]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_list_windows_and_filtering() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_list_windows_and_filtering in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        // Create test windows with different titles
        let window_opts = vec![
            WindowOptions {
                env: None,
                title: Some("alpha-wezterm-007"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            },
            WindowOptions {
                env: None,
                title: Some("beta-wezterm-007"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            },
            WindowOptions {
                env: None,
                title: Some("alpha-other-007"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            },
        ];

        let mut created_panes = Vec::new();
        for opts in window_opts {
            let pane_id = mux.open_window(&opts).expect("Should create window");
            created_panes.push(pane_id);
        }

        thread::sleep(Duration::from_millis(500));

        // Test listing all windows - should have at least one window
        let all_windows = mux.list_windows(None).expect("Should list windows");
        assert!(!all_windows.is_empty(), "Should list at least one window");
        tracing::debug!(count = all_windows.len(), "Listed all windows");

        // Test filtering by title substring
        // Note: list_windows returns window IDs, not pane IDs
        // So we test the filtering mechanism by verifying it returns results
        let alpha_windows = mux.list_windows(Some("alpha")).expect("Should list alpha windows");
        tracing::debug!(count = alpha_windows.len(), "Listed alpha windows");

        let beta_windows = mux.list_windows(Some("beta")).expect("Should list beta windows");
        tracing::debug!(count = beta_windows.len(), "Listed beta windows");

        tracing::debug!("Successfully created {} panes", created_panes.len());

        // Cleanup
        cleanup_test_panes(&mux, &created_panes);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_list_panes() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_list_panes in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let window_opts = WindowOptions {
            env: None,
            title: Some("panes-test-008"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let new_pane_id = mux.open_window(&window_opts).expect("Should create window");
        // Find the actual window ID ( tab in the context of wezterm) for the new pane
        let actual_window_id = match mux.find_tab_for_pane_id(&new_pane_id) {
            Ok(id) => id,
            Err(_) => {
                panic!("Failed to find window ID for pane ID: {}", new_pane_id);
            }
        };

        // Create a split to have multiple panes
        mux.split_pane(
            Some(&new_pane_id),
            Some(&new_pane_id),
            SplitDirection::Horizontal,
            None,
            &CommandOptions::default(),
            None,
        )
        .expect("Should create split pane");

        thread::sleep(Duration::from_millis(200));

        // List panes in the window
        let panes = mux.list_panes(&actual_window_id).expect("Should list panes");
        assert!(!panes.is_empty(), "Should have at least one pane");
        // We created one split, so should have at least 2 panes
        assert!(panes.len() >= 2, "Should have at least 2 panes after split");
        tracing::debug!(count = panes.len(), "Listed panes");

        // Cleanup - clean up all panes from this tab
        cleanup_test_panes(&mux, &panes);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_complex_layout_creation() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_complex_layout_creation in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        // Create a main window
        let window_opts = WindowOptions {
            env: None,
            title: Some("complex-layout-009"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let main_window = mux.open_window(&window_opts).expect("Should create main window");
        //
        let actual_main_window_id = match mux.find_tab_for_pane_id(&main_window) {
            Ok(id) => id,
            Err(_) => {
                panic!("Failed to find window ID for pane ID: {}", main_window);
            }
        };

        // Create a complex 3-pane layout
        // Pane 1: editor (left, 70%)
        // Pane 2: agent (top-right, 60% of right side)
        // Pane 3: logs (bottom-right, 40% of right side)

        // Create agent pane (right side)
        let agent_pane = mux
            .split_pane(
                Some(&main_window),
                Some(&main_window),
                SplitDirection::Vertical,
                Some(70),
                &CommandOptions::default(),
                None,
            )
            .expect("Should create agent pane");

        tracing::debug!(agent_pane, "Agent pane created");

        // Create logs pane (bottom of agent pane)
        let logs_pane = mux
            .split_pane(
                Some(&main_window),
                Some(&agent_pane),
                SplitDirection::Horizontal,
                Some(60),
                &CommandOptions::default(),
                None,
            )
            .expect("Should create logs pane");

        tracing::debug!(logs_pane, "Logs pane created");

        thread::sleep(Duration::from_millis(200));

        // Verify all panes exist
        let panes = mux.list_panes(&actual_main_window_id).expect("Should list panes");
        assert!(panes.len() >= 3);
        assert!(panes.contains(&main_window));
        assert!(panes.contains(&agent_pane));
        assert!(panes.contains(&logs_pane));
        tracing::debug!(count = panes.len(), "Complex layout verified");

        // Test focusing different panes
        mux.focus_pane(&main_window).expect("Should focus main window");
        thread::sleep(Duration::from_millis(50));
        mux.focus_pane(&agent_pane).expect("Should focus agent pane");
        thread::sleep(Duration::from_millis(50));
        mux.focus_pane(&logs_pane).expect("Should focus logs pane");

        // Cleanup
        cleanup_test_panes(&mux, &[main_window, agent_pane, logs_pane]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_error_handling_invalid_pane() {
        let _env = crate::test_env::EnvSnapshot::take();
        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        // Try to focus a non-existent pane
        let invalid_pane = "99999".to_string();
        let result = mux.focus_pane(&invalid_pane);

        match result {
            Ok(()) => {
                tracing::debug!("Pane might exist or command accepted");
            }
            Err(MuxError::CommandFailed(_)) => {
                tracing::debug!("Expected error for invalid pane");
            }
            Err(e) => {
                panic!("Unexpected error type: {:?}", e);
            }
        }

        // Try to send text to non-existent pane
        let result = mux.send_text(&invalid_pane, "test");
        assert!(result.is_ok() || matches!(result, Err(MuxError::CommandFailed(_))));
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_set_tab_title() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_set_tab_title in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let window_opts = WindowOptions {
            env: None,
            title: Some("original-title-010"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = mux.open_window(&window_opts).expect("Should create window");
        thread::sleep(Duration::from_millis(100));

        // Change the tab title
        mux.set_tab_title(&window_id, "new-title-010")
            .expect("set_tab_title should succeed");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!("Tab title updated successfully");

        // Verify the title change by listing windows
        // Note: We can't directly read the title back, but we can verify the operation didn't fail
        let windows = mux.list_windows(Some("new-title-010")).expect("Should list windows");
        assert!(!windows.is_empty(), "Should find window with new title");

        // Cleanup
        cleanup_test_panes(&mux, &[window_id]);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_kill_pane() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip this test in CI: wezterm mux/headless behaviour have limitations in our CI
        if std::env::var("CI").is_ok() {
            eprintln!("Skipping test_kill_pane in CI (headless wezterm)");
            return;
        }

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
        let window_opts = WindowOptions {
            env: None,
            title: Some("kill-pane-test-011"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let new_pane_id = mux.open_window(&window_opts).expect("Should create window");
        // Find the actual window ID ( tab in the context of wezterm) for the new pane
        let actual_window_id = match mux.find_tab_for_pane_id(&new_pane_id) {
            Ok(id) => id,
            Err(_) => {
                panic!("Failed to find window ID for pane ID: {}", new_pane_id);
            }
        };

        // Create a split pane
        let pane_id = mux
            .split_pane(
                Some(&new_pane_id),
                Some(&new_pane_id),
                SplitDirection::Horizontal,
                None,
                &CommandOptions::default(),
                None,
            )
            .expect("Should create split pane");

        assert!(pane_id.parse::<u32>().is_ok(), "Pane ID should be numeric");
        thread::sleep(Duration::from_millis(100));

        // Count panes before kill
        let panes_before =
            mux.list_panes(&actual_window_id).expect("Should list panes before kill");
        let count_before = panes_before.len();

        // Kill the pane
        mux.kill_pane(&pane_id).expect("kill_pane should succeed");
        thread::sleep(Duration::from_millis(100));
        tracing::debug!(pane_id, "Pane killed successfully");

        // Verify pane count decreased by one
        let panes_after = mux.list_panes(&actual_window_id).expect("Should list panes after kill");
        assert!(
            !panes_after.contains(&pane_id),
            "Killed pane should not be in list"
        );
        assert_eq!(
            panes_after.len(),
            count_before - 1,
            "Pane count should decrease by one after kill"
        );
        // Cleanup remaining panes
        cleanup_test_panes(&mux, &panes_after);
    }

    /// Verifies that version() returns a valid version string when WezTerm is available.
    #[test]
    #[serial_test::serial(env)]
    fn test_version_returns_value() {
        use ah_mux_core::Multiplexer;
        let _env = crate::test_env::EnvSnapshot::take();

        if !ensure_wezterm_ready() {
            return;
        }

        let mux = WezTermMultiplexer::new().expect("Should create WezTerm multiplexer");
        let version = Multiplexer::version(&mux);

        assert!(
            version.is_some(),
            "version() should return Some when wezterm is available"
        );
        let v = version.unwrap();
        assert!(!v.is_empty(), "version string should not be empty");
        // Version should contain at least one digit or dash (build date format)
        assert!(
            v.chars().any(|c| c.is_numeric() || c == '-'),
            "version should contain numbers or dashes"
        );
    }

    /// Regression test: a test that panics while holding a TestWezTermGuard
    /// must NOT leak the spawned wezterm-mux-server child or its socket.
    ///
    /// We construct the guard manually with a dummy `sleep` child (so this
    /// test can run even where wezterm-mux-server is unavailable), then
    /// invoke a panicking closure under `catch_unwind` and verify that the
    /// child has been reaped and the socket file removed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_wezterm_guard_drops_child_and_socket_on_panic() {
        let socket_path = format!(
            "/tmp/wt-guard-regression-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        // Touch the socket so we can prove Drop removed it.
        std::fs::write(&socket_path, "").expect("write fake socket");

        // Spawn a long-running placeholder child whose PID we own.  `sleep`
        // is universally available and gives us a real process to kill.
        let child = std::process::Command::new("sleep")
            .arg("60")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep");
        #[cfg_attr(not(unix), allow(unused_variables))]
        let child_pid = child.id();

        let socket_clone = socket_path.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = TestWezTermGuard {
                child: Some(child),
                socket_path: socket_clone,
                socket_dir: None,
            };
            panic!("simulated test failure");
        }));
        assert!(result.is_err(), "closure must panic");

        // The guard's Drop should have killed the child and removed the
        // socket.  We give the OS a moment to reap.
        for _ in 0..20 {
            #[cfg(unix)]
            unsafe {
                if libc::kill(child_pid as libc::pid_t, 0) != 0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        #[cfg(unix)]
        unsafe {
            assert_ne!(
                libc::kill(child_pid as libc::pid_t, 0),
                0,
                "TestWezTermGuard::drop must reap the spawned child (pid={})",
                child_pid
            );
        }

        assert!(
            !std::path::Path::new(&socket_path).exists(),
            "TestWezTermGuard::drop must remove the socket file at {}",
            socket_path
        );
    }

    /// GUI tests that require a running WezTerm instance with a display server.
    ///
    /// These tests run under Xvfb automatically via `just test-rust`. On Linux,
    /// they hard-fail if DISPLAY is not set or wezterm is unavailable. On other
    /// platforms, they are skipped gracefully if a display server is unavailable.
    mod gui {
        use super::*;

        /// Verifies that a test WezTerm instance can be started.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_start_wezterm_instance() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            tracing::debug!("Testing start_test_wezterm function");
            if !ensure_wezterm_ready() {
                return;
            }
            tracing::debug!("start_test_wezterm succeeded");
        }

        /// Verifies tab creation with custom title and working directory.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_open_tab_with_title_and_cwd() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let opts = WindowOptions {
                env: None,
                title: Some("wezterm-test-001"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = mux.open_window(&opts).expect("Should create window");
            // Verify the window ID is numeric
            assert!(window_id.parse::<u32>().is_ok());
            tracing::debug!(window_id, "Window created successfully");

            // Cleanup
            cleanup_test_panes(&mux, &[window_id]);
        }

        /// Verifies that a tab can be opened with focus enabled.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_open_tab_with_focus() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let opts = WindowOptions {
                env: None,
                title: Some("wezterm-focus-test-002"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: true,
                init_command: None,
            };

            let window_id = mux.open_window(&opts).expect("Should create focused window");
            assert!(window_id.parse::<u32>().is_ok());

            // Give focus operation time to complete
            thread::sleep(Duration::from_millis(200));

            // Verify the pane was created by querying its existence.
            // Note: open_window returns a pane_id (from wezterm cli spawn), while
            // list_windows returns window_ids — these are different WezTerm concepts.
            // We verify by checking list_panes which returns actual pane IDs.
            let all_windows = mux.list_windows(None).expect("Should list windows");
            let mut found = false;
            for win in &all_windows {
                if let Ok(panes) = mux.list_panes(win) {
                    if panes.contains(&window_id) {
                        found = true;
                        break;
                    }
                }
            }
            assert!(
                found,
                "Newly created pane {} should appear in some window's pane list (windows: {:?})",
                window_id, all_windows
            );
            tracing::debug!(window_id, "Focused window created successfully");

            // Cleanup
            cleanup_test_panes(&mux, &[window_id]);
        }

        /// Verifies horizontal and vertical pane splitting functionality.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_split_pane_horizontal_vertical() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            // Create a window first
            let window_opts = WindowOptions {
                env: None,
                title: Some("split-test-003"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = mux.open_window(&window_opts).expect("Should create window");

            // Test horizontal split
            let h_pane_id = mux
                .split_pane(
                    Some(&window_id),
                    Some(&window_id),
                    SplitDirection::Horizontal,
                    Some(60),
                    &CommandOptions::default(),
                    None,
                )
                .expect("Should create horizontal split");

            assert!(h_pane_id.parse::<u32>().is_ok());
            assert_ne!(h_pane_id, window_id);
            tracing::debug!(h_pane_id, "Horizontal split created");

            // Test vertical split
            let v_pane_id = mux
                .split_pane(
                    Some(&window_id),
                    Some(&h_pane_id),
                    SplitDirection::Vertical,
                    Some(50),
                    &CommandOptions::default(),
                    None,
                )
                .expect("Should create vertical split");

            assert!(v_pane_id.parse::<u32>().is_ok());
            assert_ne!(v_pane_id, h_pane_id);
            tracing::debug!(v_pane_id, "Vertical split created");

            // Cleanup
            cleanup_test_panes(&mux, &[window_id, h_pane_id, v_pane_id]);
        }

        /// Verifies pane splitting with an initial command execution.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_split_pane_with_initial_command() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let window_opts = WindowOptions {
                env: None,
                title: Some("split-cmd-test-004"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = mux.open_window(&window_opts).expect("Should create window");

            // Split with initial command
            let pane_id = mux
                .split_pane(
                    Some(&window_id),
                    Some(&window_id),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    Some("echo 'test command' && sleep 1"),
                )
                .expect("Should create split with command");

            assert!(pane_id.parse::<u32>().is_ok(), "Pane ID should be numeric");
            assert_ne!(pane_id, window_id, "Split pane should have different ID");
            // Wait for command to complete
            thread::sleep(Duration::from_millis(1200));
            // Command executed successfully if pane was created - we can't directly
            // capture output, but the split_pane call would have failed if command failed immediately
            tracing::debug!(pane_id, "Split with command created and executed");

            // Cleanup
            cleanup_test_panes(&mux, &[window_id, pane_id]);
        }

        /// Verifies command execution and text sending to panes.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_run_command_and_send_text() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let window_opts = WindowOptions {
                env: None,
                title: Some("cmd-text-test-005"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = mux.open_window(&window_opts).expect("Should create window");

            // Test run_command
            mux.run_command(
                &window_id,
                "echo 'hello from wezterm'",
                &CommandOptions::default(),
            )
            .expect("run_command should succeed");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!("Command executed successfully");

            // Test send_text
            mux.send_text(&window_id, "test input").expect("send_text should succeed");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!("Text sent successfully");

            // Cleanup
            cleanup_test_panes(&mux, &[window_id]);
        }

        /// Verifies window and pane focus switching operations.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_focus_window_and_pane() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            // Create two windows
            let window1_opts = WindowOptions {
                env: None,
                title: Some("focus-window1-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window2_opts = WindowOptions {
                env: None,
                title: Some("focus-window2-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let (window1, window2) = (
                mux.open_window(&window1_opts).expect("Should create window1"),
                mux.open_window(&window2_opts).expect("Should create window2"),
            );

            // Test focusing window1
            mux.focus_window(&window1).expect("Should focus window1");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!(window1, "Window 1 focused");

            // Test focusing window2
            mux.focus_window(&window2).expect("Should focus window2");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!(window2, "Window 2 focused");

            // Test focusing pane
            mux.focus_pane(&window1).expect("Should focus pane");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!(window1, "Pane focused");

            // Cleanup
            cleanup_test_panes(&mux, &[window1, window2]);
        }

        /// Verifies window listing with optional title filtering.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_list_windows_and_filtering() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            // Create test windows with different titles
            let window_opts = vec![
                WindowOptions {
                    env: None,
                    title: Some("alpha-wezterm-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                },
                WindowOptions {
                    env: None,
                    title: Some("beta-wezterm-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                },
                WindowOptions {
                    env: None,
                    title: Some("alpha-other-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                },
            ];

            let mut created_panes = Vec::new();
            for opts in window_opts {
                let pane_id = mux.open_window(&opts).expect("Should create window");
                created_panes.push(pane_id);
            }

            thread::sleep(Duration::from_millis(500));

            // Test listing all windows - should have at least one window
            let all_windows = mux.list_windows(None).expect("Should list windows");
            assert!(!all_windows.is_empty(), "Should list at least one window");
            tracing::debug!(count = all_windows.len(), "Listed all windows");

            // Test filtering by title substring
            // Note: list_windows returns window IDs, not pane IDs
            // So we test the filtering mechanism by verifying it returns results
            let alpha_windows = mux.list_windows(Some("alpha")).expect("Should list alpha windows");
            tracing::debug!(count = alpha_windows.len(), "Listed alpha windows");

            let beta_windows = mux.list_windows(Some("beta")).expect("Should list beta windows");
            tracing::debug!(count = beta_windows.len(), "Listed beta windows");

            tracing::debug!("Successfully created {} panes", created_panes.len());

            // Cleanup
            cleanup_test_panes(&mux, &created_panes);
        }

        /// Verifies listing of panes within a tab.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_list_panes() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let window_opts = WindowOptions {
                env: None,
                title: Some("panes-test-008"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let new_pane_id = mux.open_window(&window_opts).expect("Should create window");
            // Find the actual window ID ( tab in the context of wezterm) for the new pane
            let actual_window_id = match mux.find_tab_for_pane_id(&new_pane_id) {
                Ok(id) => id,
                Err(_) => {
                    panic!("Failed to find window ID for pane ID: {}", new_pane_id);
                }
            };

            // Create a split to have multiple panes
            mux.split_pane(
                Some(&new_pane_id),
                Some(&new_pane_id),
                SplitDirection::Horizontal,
                None,
                &CommandOptions::default(),
                None,
            )
            .expect("Should create split pane");

            thread::sleep(Duration::from_millis(200));

            // List panes in the window
            let panes = mux.list_panes(&actual_window_id).expect("Should list panes");
            assert!(!panes.is_empty(), "Should have at least one pane");
            // We created one split, so should have at least 2 panes
            assert!(panes.len() >= 2, "Should have at least 2 panes after split");
            tracing::debug!(count = panes.len(), "Listed panes");

            // Cleanup - clean up all panes from this tab
            cleanup_test_panes(&mux, &panes);
        }

        /// Verifies creation of a complex 3-pane layout (editor, agent, logs).
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_complex_layout_creation() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            // Create a main window
            let window_opts = WindowOptions {
                env: None,
                title: Some("complex-layout-009"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let main_window = mux.open_window(&window_opts).expect("Should create main window");
            //
            let actual_main_window_id = match mux.find_tab_for_pane_id(&main_window) {
                Ok(id) => id,
                Err(_) => {
                    panic!("Failed to find window ID for pane ID: {}", main_window);
                }
            };

            // Create a complex 3-pane layout
            // Pane 1: editor (left, 70%)
            // Pane 2: agent (top-right, 60% of right side)
            // Pane 3: logs (bottom-right, 40% of right side)

            // Create agent pane (right side)
            let agent_pane = mux
                .split_pane(
                    Some(&main_window),
                    Some(&main_window),
                    SplitDirection::Vertical,
                    Some(70),
                    &CommandOptions::default(),
                    None,
                )
                .expect("Should create agent pane");

            tracing::debug!(agent_pane, "Agent pane created");

            // Create logs pane (bottom of agent pane)
            let logs_pane = mux
                .split_pane(
                    Some(&main_window),
                    Some(&agent_pane),
                    SplitDirection::Horizontal,
                    Some(60),
                    &CommandOptions::default(),
                    None,
                )
                .expect("Should create logs pane");

            tracing::debug!(logs_pane, "Logs pane created");

            thread::sleep(Duration::from_millis(200));

            // Verify all panes exist
            let panes = mux.list_panes(&actual_main_window_id).expect("Should list panes");
            assert!(panes.len() >= 3);
            assert!(panes.contains(&main_window));
            assert!(panes.contains(&agent_pane));
            assert!(panes.contains(&logs_pane));
            tracing::debug!(count = panes.len(), "Complex layout verified");

            // Test focusing different panes
            mux.focus_pane(&main_window).expect("Should focus main window");
            thread::sleep(Duration::from_millis(50));
            mux.focus_pane(&agent_pane).expect("Should focus agent pane");
            thread::sleep(Duration::from_millis(50));
            mux.focus_pane(&logs_pane).expect("Should focus logs pane");

            // Cleanup
            cleanup_test_panes(&mux, &[main_window, agent_pane, logs_pane]);
        }

        /// Verifies graceful error handling for operations on invalid panes.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_error_handling_invalid_pane() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            // Try to focus a non-existent pane
            let invalid_pane = "99999".to_string();
            let result = mux.focus_pane(&invalid_pane);

            match result {
                Ok(()) => {
                    tracing::debug!("Pane might exist or command accepted");
                }
                Err(MuxError::CommandFailed(_)) => {
                    tracing::debug!("Expected error for invalid pane");
                }
                Err(e) => {
                    panic!("Unexpected error type: {:?}", e);
                }
            }

            // Try to send text to non-existent pane
            let result = mux.send_text(&invalid_pane, "test");
            assert!(result.is_ok() || matches!(result, Err(MuxError::CommandFailed(_))));
        }

        /// Verifies setting tab title after creation.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_set_tab_title() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let window_opts = WindowOptions {
                env: None,
                title: Some("original-title-010"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = mux.open_window(&window_opts).expect("Should create window");
            thread::sleep(Duration::from_millis(100));

            // Change the tab title
            mux.set_tab_title(&window_id, "new-title-010")
                .expect("set_tab_title should succeed");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!("Tab title updated successfully");

            // Verify the title change by listing windows
            // Note: We can't directly read the title back, but we can verify the operation didn't fail
            let windows = mux.list_windows(Some("new-title-010")).expect("Should list windows");
            assert!(!windows.is_empty(), "Should find window with new title");

            // Cleanup
            cleanup_test_panes(&mux, &[window_id]);
        }

        /// Verifies pane killing and pane count decreases correctly.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_kill_pane() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            if !ensure_wezterm_ready() {
                return;
            }

            let mux = WezTermMultiplexer::new().expect("Should create WezTermMultiplexer");
            let window_opts = WindowOptions {
                env: None,
                title: Some("kill-pane-test-011"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let new_pane_id = mux.open_window(&window_opts).expect("Should create window");
            // Find the actual window ID ( tab in the context of wezterm) for the new pane
            let actual_window_id = match mux.find_tab_for_pane_id(&new_pane_id) {
                Ok(id) => id,
                Err(_) => {
                    panic!("Failed to find window ID for pane ID: {}", new_pane_id);
                }
            };

            // Create a split pane
            let pane_id = mux
                .split_pane(
                    Some(&new_pane_id),
                    Some(&new_pane_id),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    None,
                )
                .expect("Should create split pane");

            assert!(pane_id.parse::<u32>().is_ok(), "Pane ID should be numeric");
            thread::sleep(Duration::from_millis(100));

            // Count panes before kill
            let panes_before =
                mux.list_panes(&actual_window_id).expect("Should list panes before kill");
            let count_before = panes_before.len();

            // Kill the pane
            mux.kill_pane(&pane_id).expect("kill_pane should succeed");
            thread::sleep(Duration::from_millis(100));
            tracing::debug!(pane_id, "Pane killed successfully");

            // Verify pane count decreased by one
            let panes_after =
                mux.list_panes(&actual_window_id).expect("Should list panes after kill");
            assert!(
                !panes_after.contains(&pane_id),
                "Killed pane should not be in list"
            );
            assert_eq!(
                panes_after.len(),
                count_before - 1,
                "Pane count should decrease by one after kill"
            );
            // Cleanup remaining panes
            cleanup_test_panes(&mux, &panes_after);
        }
    }

    /// A pane's environment values must never reach the log; their names may.
    ///
    /// `split_pane` and `run_command` were `#[instrument(skip(self))]`, so the
    /// derived `Debug` of their `CommandOptions` put every value into the span
    /// (at INFO, repeated on each event inside it), and `split_pane` logged
    /// the shell command it built, whose `export KEY='VALUE'` statements
    /// carried the values again (a private launcher carries them now, see
    /// `crate::pane_env`). A stand-in `wezterm` first on `PATH` answers the
    /// CLI calls and runs the new pane's program, so no mux server is needed
    /// or started (see `crate::env_transport_tests::Sandbox`); a recorder as
    /// the pane's command shows the value still reaches the pane.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn pane_env_values_never_reach_the_log() {
        use crate::env_transport_tests::{PaneProgram, RunPanes, Sandbox};

        let _env = crate::test_env::EnvSnapshot::take();
        let mut sandbox = Sandbox::new("wezterm-pane-env-values-never-reach-the-log");
        sandbox.stand_in(
            "wezterm",
            "42",
            PaneProgram::ArgvAfterDoubleDash,
            RunPanes::Yes,
        );
        let recorder = sandbox.recorder("SECRET_TOKEN");
        let mux = WezTermMultiplexer {
            version: "stand-in".to_string(),
        };

        let env = [("SECRET_TOKEN", "xyz123")];
        let opts = CommandOptions {
            cwd: None,
            env: Some(&env),
        };
        let ((split, run), logs) =
            crate::test_log_capture::capture_logs("wezterm-pane-env-values", || {
                let split = mux.split_pane(
                    None,
                    None,
                    SplitDirection::Vertical,
                    None,
                    &opts,
                    Some(&recorder.command()),
                );
                let run = mux.run_command(&"42".to_string(), "echo hi", &opts);
                (split, run)
            });
        let pane_log = sandbox.save_log();

        assert_eq!(
            split.as_deref().ok(),
            Some("42"),
            "split_pane should succeed against the stand-in: {split:?}; {}; {pane_log}",
            logs.location()
        );
        assert!(
            run.is_ok(),
            "run_command should succeed against the stand-in: {run:?}; {}; {pane_log}",
            logs.location()
        );
        recorder.assert_received("xyz123", &pane_log);
        logs.assert_env_value_never_logged("SECRET_TOKEN", "xyz123");
    }

    /// A pane's environment values must never be on a command line.
    ///
    /// `split_pane` ran the pane as `bash -lc "env PATH=... bash -c 'export
    /// KEY='VALUE' && <cmd> && exec bash -l'"`, so every value was on the
    /// argv of `wezterm cli` and of both shells of the pane, which any local
    /// user can read. The stand-in `wezterm` runs the pane's program as the
    /// mux server would (see `crate::env_transport_tests`).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn pane_env_values_never_reach_a_command_line() {
        use crate::env_transport_tests::{
            PaneProgram, RunPanes, SECRET_KEY, SECRET_VALUE, Sandbox, options,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        let mut sandbox = Sandbox::new("wezterm_pane_env_values_never_reach_a_command_line");
        sandbox.stand_in(
            "wezterm",
            "42",
            PaneProgram::ArgvAfterDoubleDash,
            RunPanes::Yes,
        );
        let recorder = sandbox.recorder(SECRET_KEY);
        let mux = WezTermMultiplexer {
            version: "stand-in".to_string(),
        };

        let env = [(SECRET_KEY, SECRET_VALUE)];
        let split = mux.split_pane(
            None,
            None,
            SplitDirection::Vertical,
            None,
            &options(&env),
            Some(&recorder.command()),
        );
        let log = sandbox.save_log();

        assert_eq!(
            split.as_deref().ok(),
            Some("42"),
            "split_pane should succeed against the stand-in: {split:?}; {log}"
        );
        sandbox.assert_value_on_no_command_line(SECRET_VALUE, &log);
        recorder.assert_received(SECRET_VALUE, &log);
    }

    /// A value reaches the pane's program byte for byte, whatever shell
    /// syntax it contains, and none of that syntax is ever executed.
    ///
    /// Each variable became `export KEY='VALUE'` with the value pasted in
    /// unescaped, inside a command that was itself pasted between single
    /// quotes: a `'` in a value ended the quoting, so the rest of the value
    /// was parsed as shell code — `$(...)` ran, and the value the pane got
    /// was cut and changed.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn pane_env_values_reach_the_pane_byte_for_byte() {
        use crate::env_transport_tests::{PaneProgram, RunPanes, SECRET_KEY, Sandbox, options};
        let _env = crate::test_env::EnvSnapshot::take();
        let mut sandbox = Sandbox::new("wezterm_pane_env_values_reach_the_pane_byte_for_byte");
        sandbox.stand_in(
            "wezterm",
            "42",
            PaneProgram::ArgvAfterDoubleDash,
            RunPanes::Yes,
        );
        let recorder = sandbox.recorder(SECRET_KEY);
        let mux = WezTermMultiplexer {
            version: "stand-in".to_string(),
        };

        let dollar = sandbox.canary("substituted-by-dollar-paren");
        let backtick = sandbox.canary("substituted-by-backtick");
        let value = format!(
            "it's $(touch {}) `touch {}` \"double\" \\ back\nsecond line\n",
            dollar.display(),
            backtick.display()
        );
        let env = [(SECRET_KEY, value.as_str())];
        let split = mux.split_pane(
            None,
            None,
            SplitDirection::Vertical,
            None,
            &options(&env),
            Some(&recorder.command()),
        );
        let log = sandbox.save_log();

        assert_eq!(
            split.as_deref().ok(),
            Some("42"),
            "split_pane should succeed against the stand-in: {split:?}; {log}"
        );
        assert!(
            !dollar.exists() && !backtick.exists(),
            "shell syntax inside a pane environment value was executed; {log}"
        );
        recorder.assert_received(&value, &log);
    }
}

#[cfg(all(test, unix))]
#[path = "prompt_injection_tests/wezterm.rs"]
mod prompt_injection_tests;
