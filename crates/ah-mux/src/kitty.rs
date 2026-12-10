// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! kitty multiplexer implementation
//!
//! Implements the Multiplexer trait for kitty using its remote control interface.
//! Based on the kitty integration guide in specs/Terminal-Multiplexers/kitty.md
//!
//! ## Configuration Required
//!
//! Remote control must be enabled in `~/.config/kitty/kitty.conf`:
//!
//! ```conf
//! # Enable remote control (required for all kitty @ commands)
//! allow_remote_control yes
//!
//! # Set up UNIX socket for external control (scripts, other terminals)
//! # Kitty creates this socket file automatically when it starts
//! listen_on unix:/tmp/kitty-ah.sock
//!
//! # Enable layout splitting for more flexible window management
//! enabled_layouts splits
//! ```
//!
//! ## Usage
//!
//! - **From within Kitty:** Commands work without `--to` flag (uses stdio/environment)
//! - **From external scripts/terminals:** Must use socket path via `with_socket_path()` or
//!   set `KITTY_LISTEN_ON` environment variable
//!
//! ## Limitations
//!
//! - **Split sizes:** Kitty does not support custom split size percentages. Split sizes are
//!   determined automatically by kitty's layout algorithm. The `percent` parameter in
//!   `split_pane()` is ignored.
//!
//! See: <https://sw.kovidgoyal.net/kitty/remote-control/>

use crate::pane_env::{LaunchPlan, PaneEnvLauncher, Word, path_then};
use crate::utils::{
    TimedCommandError, command_line_in_dir, command_output_with_timeout, sanitize_args_for_logging,
    typed_command_line,
};
use ah_mux_core::TestMultiplexer;
use ah_mux_core::*;
use std::ffi::OsStr;
use std::process::Command;
use std::time::Duration;
use tracing::{debug, error, info, instrument, warn};

const DEFAULT_KITTY_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

fn kitty_command_timeout() -> Duration {
    std::env::var("AH_KITTY_COMMAND_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_KITTY_COMMAND_TIMEOUT)
}

/// Resolve the kitty remote-control socket path the test harness wants this
/// process to use.
///
/// Resolution priority (first match wins):
/// 1. `KITTY_TEST_LISTEN_ON` — explicit test override.  Each test process
///    sets a distinct socket so concurrent multiplexer tests cannot collide.
///    This mirrors `TMUX_TEST_SOCKET` and `ZELLIJ_TEST_SOCKET_DIR`.
/// 2. `KITTY_LISTEN_ON` — upstream kitty environment variable consulted by
///    `kitten @` and inherited by spawned kitty instances.
/// 3. `None` — production: the multiplexer relies on the user's configured
///    `listen_on` setting in `kitty.conf`.
pub fn resolve_kitty_socket_path() -> Option<String> {
    if let Ok(socket) = std::env::var("KITTY_TEST_LISTEN_ON") {
        return Some(socket);
    }
    if let Ok(socket) = std::env::var("KITTY_LISTEN_ON") {
        return Some(socket);
    }
    None
}

/// Build a `Command` for the kitty CLI that propagates the per-test
/// `KITTY_LISTEN_ON` override into the child.
///
/// Production callers that already know the socket use [`KittyMultiplexer`]
/// methods which interpolate `--to unix:<path>` into `kitty @` invocations.
/// This helper is for ad-hoc test code that needs to invoke the kitty
/// binary directly while still honouring per-test isolation.
pub fn kitty_command() -> Command {
    let mut cmd = Command::new("kitty");
    if let Some(socket) = resolve_kitty_socket_path() {
        cmd.env("KITTY_LISTEN_ON", socket);
    }
    cmd
}

/// kitty multiplexer implementation
///
/// Provides remote control of kitty terminal emulator via `kitty @` commands.
/// Supports both internal control (from within kitty) and external control
/// (from other terminals/scripts via UNIX socket).
#[derive(Debug)]
pub struct KittyMultiplexer {
    /// Socket path for remote control.
    ///
    /// - None: Uses stdio (for commands within kitty)
    /// - Some(path): Uses socket connection (for external control)
    ///
    /// Defaults to KITTY_LISTEN_ON environment variable if set
    socket_path: Option<String>,
}

impl Default for KittyMultiplexer {
    fn default() -> Self {
        Self {
            socket_path: std::env::var("KITTY_LISTEN_ON").ok(),
        }
    }
}

impl KittyMultiplexer {
    pub fn new() -> Result<Self, MuxError> {
        // Run configuration checks to ensure kitty is properly set up
        // This validates that kitty is installed, remote control is enabled,
        // and layout splitting is configured before creating the instance
        let kitty = Self::default();
        kitty.check_configuration()?;

        Ok(kitty)
    }

    /// Create a KittyMultiplexer instance for testing without configuration checks
    ///
    /// This constructor is used by the test framework, which starts its own kitty
    /// instance with a temporary configuration. It only verifies that kitty is installed.
    ///
    /// # Returns
    /// * `Ok(KittyMultiplexer)` if kitty is installed
    /// * `Err(MuxError)` if kitty is not available
    pub fn new_for_testing() -> Result<Self, MuxError> {
        let kitty = Self::default();

        // Only check if kitty is installed, not the user's configuration
        // The test framework will start its own kitty instance with proper config
        if !kitty.check_kitty_installed()? {
            return Err(MuxError::NotAvailable("kitty"));
        }

        Ok(kitty)
    }

    pub fn with_socket_path(socket_path: String) -> Self {
        Self {
            socket_path: Some(socket_path),
        }
    }

    /// Run a kitty @ command and return its output
    ///
    /// Executes kitty remote control commands via `kitty @` interface.
    /// Uses socket connection if socket_path is set, otherwise uses stdio (for commands within kitty).
    ///
    /// See: https://sw.kovidgoyal.net/kitty/remote-control/
    ///
    /// The span records the `kitty @` subcommand, not `args`: they carry a new
    /// pane's environment as `--env KEY=VALUE` and the text a pane is sent,
    /// and a span's fields are repeated on every event inside it, at the
    /// span's level (INFO). The DEBUG event below logs the arguments through
    /// [`sanitize_args_for_logging`], which redacts the environment values.
    #[instrument(skip(self, args), fields(component = "ah_mux", operation = "run_kitty_command", socket_path = ?self.socket_path, subcommand = args.first().copied().unwrap_or_default()))]
    fn run_kitty_command(&self, args: &[&str]) -> Result<String, MuxError> {
        self.run_kitty_program_command(OsStr::new("kitty"), args, kitty_command_timeout())
    }

    /// [`Self::run_kitty_command`] with `stdin` written to the command's
    /// standard input (the text of `send-text --stdin`).
    #[instrument(skip(self, stdin), fields(component = "ah_mux", operation = "run_kitty_command", socket_path = ?self.socket_path, args = ?args, stdin_bytes = stdin.len()))]
    fn run_kitty_command_with_stdin(
        &self,
        args: &[&str],
        stdin: &[u8],
    ) -> Result<String, MuxError> {
        self.run_kitty_program_command_with_stdin(
            OsStr::new("kitty"),
            args,
            Some(stdin),
            kitty_command_timeout(),
        )
    }

    fn run_kitty_program_command(
        &self,
        kitty_program: &OsStr,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, MuxError> {
        self.run_kitty_program_command_with_stdin(kitty_program, args, None, timeout)
    }

    fn run_kitty_program_command_with_stdin(
        &self,
        kitty_program: &OsStr,
        args: &[&str],
        stdin: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<String, MuxError> {
        // Bound remote-control calls so unavailable GUI/session sockets cannot
        // hang the caller until the outer test or application timeout fires.
        let cmd_args = self.build_kitty_args(args);
        let str_args: Vec<&str> = cmd_args.iter().map(|s| s.as_str()).collect();
        debug!(args = ?sanitize_args_for_logging(&str_args), "Executing kitty @ command");

        // Execute the kitty @ command
        let mut command = Command::new(kitty_program);
        command.args(&str_args);
        let output = command_output_with_timeout(command, stdin, timeout).map_err(|error| {
            if error.io_kind() == Some(std::io::ErrorKind::NotFound) {
                error!("kitty command not found");
                MuxError::NotAvailable("kitty")
            } else {
                match error {
                    TimedCommandError::Timeout {
                        timeout, output, ..
                    } => {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        error!(
                            timeout_seconds = timeout.as_secs_f64(),
                            stdout = %stdout.trim(),
                            stderr = %stderr.trim(),
                            "kitty @ command timed out"
                        );
                        MuxError::CommandFailed(format!(
                            "kitty @ command timed out after {:?}; stdout: {}; stderr: {}",
                            timeout,
                            stdout.trim(),
                            stderr.trim()
                        ))
                    }
                    other => {
                        error!(error = %other, "Failed to execute kitty command");
                        MuxError::CommandFailed(format!(
                            "Failed to execute kitty command: {}",
                            other
                        ))
                    }
                }
            }
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);

            // Check for specific error messages indicating remote control issues
            if stderr.contains("Remote control is disabled") {
                error!("kitty remote control is disabled");
                return Err(MuxError::CommandFailed(
                    "Remote control is disabled. Add 'allow_remote_control yes' to ~/.config/kitty/kitty.conf".to_string(),
                ));
            }

            if stderr.contains("Could not connect") || stderr.contains("no socket") {
                error!(stderr = %stderr, "Could not connect to kitty socket");
                return Err(MuxError::CommandFailed(format!(
                    "Could not connect to kitty socket. Ensure kitty is running with 'listen_on unix:/tmp/kitty-ah.sock' in kitty.conf. Error: {}",
                    stderr
                )));
            }

            error!(stderr = %stderr, "kitty @ command failed");
            return Err(MuxError::CommandFailed(format!(
                "kitty @ command failed: {}",
                stderr
            )));
        }

        let result = String::from_utf8_lossy(&output.stdout).to_string();
        debug!(output_length = %result.len(), "kitty @ command executed successfully");
        Ok(result)
    }

    /// Build kitty command arguments (helper method)
    fn build_kitty_args(&self, args: &[&str]) -> Vec<String> {
        let mut cmd_args = vec!["@".to_string()];

        // Add socket path if specified
        if let Some(socket) = &self.socket_path {
            // Ensure socket path is properly formatted with protocol
            let socket_path = if socket.starts_with("unix:") {
                socket.clone()
            } else {
                format!("unix:{}", socket)
            };
            cmd_args.extend_from_slice(&["--to".to_string(), socket_path]);
        }

        // Add the actual command arguments
        cmd_args.extend(args.iter().map(|s| s.to_string()));
        cmd_args
    }

    /// Type `text` into window `pane` exactly as given.
    ///
    /// The text goes to `kitty @ send-text --stdin` on standard input, which
    /// kitty sends as is. A TEXT argument would be decoded first, by Python
    /// and ANSI-C escape rules (`\'`, `\\`, `\x1b`, `\n`, …): that turns the
    /// `'\''` of a caller's quoted command line into `'''`, so what the caller
    /// quoted reaches the pane's shell unquoted. A TEXT argument that starts
    /// with `-` would also be read as an option (`--from-file=<path>` sends
    /// that file). See
    /// <https://sw.kovidgoyal.net/kitty/remote-control/#kitten-send-text>
    /// ("--stdin: … the text is sent as is, not interpreted for escapes").
    fn send_text_as_is(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        let match_arg = format!("id:{}", pane);
        self.run_kitty_command_with_stdin(
            &["send-text", "--match", &match_arg, "--stdin"],
            text.as_bytes(),
        )?;
        Ok(())
    }

    /// Get the window ID from kitty's launch output
    /// kitty @ launch returns the window ID
    fn parse_window_id_from_output(&self, output: &str) -> Result<String, MuxError> {
        // kitty @ launch returns just the window ID
        let window_id = output.trim();
        if window_id.is_empty() {
            return Err(MuxError::CommandFailed(
                "kitty @ launch returned empty window ID".to_string(),
            ));
        }
        Ok(window_id.to_string())
    }

    /// Get the pane ID from kitty's launch output
    /// For kitty, panes are also identified by window IDs since each pane is a separate window
    fn parse_pane_id_from_output(&self, output: &str) -> Result<String, MuxError> {
        // In kitty's model, each pane is a separate window, so pane ID is the same as window ID
        self.parse_window_id_from_output(output)
    }

    /// Get the focused window ID in the currently focused tab.
    pub fn get_focused_tab_window_id(&self) -> Result<String, MuxError> {
        let output = self.run_kitty_command(&["ls"])?;

        // Parse JSON to find the focused window
        let json: serde_json::Value = serde_json::from_str(&output).map_err(|e| {
            MuxError::CommandFailed(format!("Failed to parse kitty @ ls JSON: {}", e))
        })?;

        // The structure is: array of OS windows -> tabs -> windows.
        // Return the focused window within the focused tab. Tab IDs and
        // window IDs can diverge once a long-lived kitty server has created
        // multiple tabs, while the Multiplexer API tracks windows/panes.
        if let Some(os_windows) = json.as_array() {
            for os_window in os_windows {
                if let Some(tabs) = os_window.get("tabs").and_then(|t| t.as_array()) {
                    for tab in tabs {
                        if tab.get("is_focused").and_then(|f| f.as_bool()).unwrap_or(false) {
                            if let Some(windows) = tab.get("windows").and_then(|w| w.as_array()) {
                                for window in windows {
                                    if window
                                        .get("is_focused")
                                        .and_then(|f| f.as_bool())
                                        .unwrap_or(false)
                                    {
                                        if let Some(id) = window.get("id").and_then(|i| i.as_u64())
                                        {
                                            return Ok(id.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Err(MuxError::CommandFailed(
            "Could not find focused tab window in kitty @ ls output".to_string(),
        ))
    }
    /// Get the currently focused window ID
    pub fn get_focused_pane_window_id(&self) -> Result<String, MuxError> {
        let output = self.run_kitty_command(&["ls"])?;

        // Parse JSON to find the focused window
        let json: serde_json::Value = serde_json::from_str(&output).map_err(|e| {
            MuxError::CommandFailed(format!("Failed to parse kitty @ ls JSON: {}", e))
        })?;

        // The structure is: array of OS windows -> tabs -> windows (panes)
        // We are interested of the focused pane in the focused tab
        if let Some(os_windows) = json.as_array() {
            for os_window in os_windows {
                if let Some(tabs) = os_window.get("tabs").and_then(|t| t.as_array()) {
                    for tab in tabs {
                        if tab.get("is_focused").and_then(|f| f.as_bool()).unwrap_or(false) {
                            if let Some(windows) = tab.get("windows").and_then(|w| w.as_array()) {
                                for window in windows {
                                    if window
                                        .get("is_focused")
                                        .and_then(|f| f.as_bool())
                                        .unwrap_or(false)
                                    {
                                        if let Some(id) = window.get("id").and_then(|i| i.as_u64())
                                        {
                                            return Ok(id.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Err(MuxError::CommandFailed(
            "Could not find focused window in kitty @ ls output".to_string(),
        ))
    }

    /// Get the currently focused window title
    pub fn get_window_title(&self, window_id: String) -> Result<String, MuxError> {
        let output = self.run_kitty_command(&["ls"])?;

        // Parse JSON to find the focused window
        let json: serde_json::Value = serde_json::from_str(&output).map_err(|e| {
            MuxError::CommandFailed(format!("Failed to parse kitty @ ls JSON: {}", e))
        })?;

        // The structure is: array of OS windows -> tabs -> windows
        if let Some(os_windows) = json.as_array() {
            for os_window in os_windows {
                if let Some(tabs) = os_window.get("tabs").and_then(|t| t.as_array()) {
                    for tab in tabs {
                        if let Some(windows) = tab.get("windows").and_then(|w| w.as_array()) {
                            for window in windows {
                                if window.get("id").and_then(|f| f.as_u64()).unwrap_or(0)
                                    == window_id.parse::<u64>().unwrap_or(0)
                                {
                                    if let Some(title) =
                                        window.get("title").and_then(|i| i.as_str())
                                    {
                                        return Ok(title.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Err(MuxError::CommandFailed(
            "Could not find focused window in kitty @ ls output".to_string(),
        ))
    }

    /// Get detailed window information
    ///
    /// Returns a list of (window_id, title) tuples by parsing kitty @ ls JSON output.
    /// See: https://sw.kovidgoyal.net/kitty/remote-control/#kitty-ls
    pub fn list_windows_detailed(&self) -> Result<Vec<(String, String)>, MuxError> {
        // Get list of windows as JSON
        let output = self.run_kitty_command(&["ls"])?;

        // Parse JSON to extract window IDs and titles
        let json: serde_json::Value = serde_json::from_str(&output).map_err(|e| {
            MuxError::CommandFailed(format!("Failed to parse kitty @ ls JSON: {}", e))
        })?;

        // Expected structure: array of OS windows, each with tabs, each with windows
        let mut windows = Vec::new();

        if let Some(os_windows) = json.as_array() {
            for os_window in os_windows {
                if let Some(tabs) = os_window.get("tabs").and_then(|t| t.as_array()) {
                    for tab in tabs {
                        if let Some(window_list) = tab.get("windows").and_then(|w| w.as_array()) {
                            for window in window_list {
                                if let (Some(id), Some(title)) = (
                                    window.get("id").and_then(|i| i.as_u64()),
                                    window.get("title").and_then(|t| t.as_str()),
                                ) {
                                    windows.push((id.to_string(), title.to_string()));
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(windows)
    }

    /// Check if a window with the given ID exists
    pub fn window_exists(&self, window_id: &str) -> Result<bool, MuxError> {
        let windows = self.list_windows_detailed()?;
        Ok(windows.iter().any(|(id, _)| id == window_id))
    }

    /// Check if kitty remote control and layout splitting are properly configured
    ///
    /// This provides detailed feedback about configuration issues.
    /// Use this to diagnose why kitty multiplexer functionality isn't working.
    ///
    /// Instead of failing fast, this method collects all configuration problems
    /// and reports them together for a better user experience.
    pub fn check_configuration(&self) -> Result<(), MuxError> {
        let mut config_errors = Vec::new();

        // Check if kitty is installed
        let kitty_exists = self.check_kitty_installed()?;

        if !kitty_exists {
            warn!("Kitty is not installed or not in PATH");
            config_errors.push("Kitty is not installed or not in PATH.".to_string());
            // If kitty is not installed, no point checking further configuration
            return Err(MuxError::ConfigurationError(config_errors.join("\n")));
        }
        debug!("Kitty is installed and in PATH");

        // Check remote control configuration
        debug!("Checking kitty default configuration for remote control");
        let check_remote_control_from_config =
            self.check_remote_control_from_config().unwrap_or_else(|e| {
                debug!("Error checking remote control from config: {}", e);
                false
            });

        if !check_remote_control_from_config {
            warn!("Kitty remote control is not enabled.");

            config_errors.push(
                    "Remote control is disabled. Add 'allow_remote_control yes' to ~/.config/kitty/kitty.conf"
                        .to_string()
                );
        }

        // Check socket configuration
        let check_socket_from_config =
            self.check_listen_on_socket_from_config().unwrap_or_else(|e| {
                debug!("Error checking socket from config: {}", e);
                false
            });

        if !check_socket_from_config {
            warn!("Kitty listen_on socket is not set.");
            config_errors.push(
                "Socket listening is not configured. Add 'listen_on unix:/tmp/kitty-ah.sock' to ~/.config/kitty/kitty.conf"
                    .to_string()
            );
        }

        // Check layout splitting configuration
        let check_enabled_layouts_from_config =
            self.check_enable_layout_split_from_config().unwrap_or_else(|e| {
                debug!("Error checking layout splitting from config: {}", e);
                false
            });

        if !check_enabled_layouts_from_config {
            warn!("Kitty layout splitting is not enabled.");
            config_errors.push(
                "Layout splitting is disabled. Add 'enabled_layouts splits' to ~/.config/kitty/kitty.conf"
                    .to_string()
            );
        }

        // If we have any configuration errors, return them all together
        if !config_errors.is_empty() {
            let mut error_parts = vec![
                "Kitty configuration issues found:".to_string(),
                "".to_string(), // Empty line
            ];

            // Add numbered errors
            for (i, err) in config_errors.iter().enumerate() {
                error_parts.push(format!("{}. {}", i + 1, err));
            }

            error_parts.push("".to_string()); // Empty line
            error_parts.push("Then restart kitty.".to_string());

            let error_message = error_parts.join("\n");
            return Err(MuxError::ConfigurationError(error_message));
        }

        debug!("All kitty configuration checks passed");
        Ok(())
    }

    pub fn check_kitty_installed(&self) -> Result<bool, MuxError> {
        let mut probe = Command::new("kitty");
        probe.arg("--version");
        let status = crate::utils::probe_succeeds(probe);
        Ok(status)
    }

    /// Read the default kitty configuration file
    ///
    /// Reads the kitty configuration from `~/.config/kitty/kitty.conf`.
    /// This is useful for checking if remote control is properly configured.
    ///
    /// Returns the configuration file contents as a string.
    pub fn read_default_config(&self) -> Result<String, MuxError> {
        // Get the home directory
        let home_dir = std::env::var("HOME").map_err(|_| {
            MuxError::CommandFailed("HOME environment variable not set".to_string())
        })?;

        // Construct the path to kitty.conf
        let config_path =
            std::path::Path::new(&home_dir).join(".config").join("kitty").join("kitty.conf");

        debug!("Reading kitty config from {}", config_path.display());
        // Read the configuration file
        std::fs::read_to_string(&config_path).map_err(|e| {
            MuxError::CommandFailed(format!(
                "Failed to read kitty config at {}: {}",
                config_path.display(),
                e
            ))
        })
    }

    /// Check if remote control is enabled in the kitty config
    ///
    /// Parses the config file and checks for an active (non-commented) line
    /// containing "allow_remote_control yes".
    pub fn check_remote_control_from_config(&self) -> Result<bool, MuxError> {
        let config = self.read_default_config()?;

        // Check each line for the setting, ignoring comments
        for line in config.lines() {
            let trimmed = line.trim();
            // Skip empty lines and comments
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // Check if this line contains the setting we're looking for
            if trimmed.contains("allow_remote_control") && trimmed.contains("yes") {
                debug!("allow_remote_control is enabled in default config");
                return Ok(true);
            }
        }

        warn!("allow_remote_control is not enabled in default config");
        Ok(false)
    }

    /// Check if listen_on unix:/tmp/kitty-ah.sock is set in the kitty config
    ///
    /// Parses the config file and checks for an active (non-commented) line
    /// containing "listen_on unix:/tmp/kitty-ah.sock".
    pub fn check_listen_on_socket_from_config(&self) -> Result<bool, MuxError> {
        let config = self.read_default_config()?;

        // Check each line for the setting, ignoring comments
        for line in config.lines() {
            let trimmed = line.trim();

            // Skip empty lines and comments
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // Check if this line contains the setting we're looking for
            if trimmed.contains("listen_on") && trimmed.contains("unix:/tmp/kitty-ah.sock") {
                debug!("listen_on unix:/tmp/kitty-ah.sock is set in default config");
                return Ok(true);
            }
        }

        warn!("listen_on unix:/tmp/kitty-ah.sock is not set in default config");
        Ok(false)
    }

    /// Check if layout split is enabled in the kitty config
    ///
    /// Parses the config file and checks for an active (non-commented) line
    /// containing "enabled_layouts splits".
    pub fn check_enable_layout_split_from_config(&self) -> Result<bool, MuxError> {
        let config = self.read_default_config()?;

        // Check each line for the setting, ignoring comments
        for line in config.lines() {
            let trimmed = line.trim();
            // Skip empty lines and comments
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // Check if this line contains the setting we're looking for
            if trimmed.contains("enabled_layouts") && trimmed.contains("splits") {
                debug!("enabled_layouts is enabled in default config");
                return Ok(true);
            }
        }
        warn!("enabled_layouts is not enabled in default config");
        Ok(false)
    }
}

impl Multiplexer for KittyMultiplexer {
    fn id(&self) -> &'static str {
        "kitty"
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "is_available"))]
    fn is_available(&self) -> bool {
        debug!("Checking kitty availability");

        // Check if kitty command exists
        let kitty_exists = self.check_kitty_installed();
        match kitty_exists {
            Ok(true) => {
                debug!("kitty command found");
            }
            Ok(false) => {
                debug!("kitty command not found");
                return false;
            }
            Err(e) => {
                warn!("Failed to check kitty installation: {}", e);
                return false;
            }
        }

        // In testing mode, skip configuration checks - the test framework
        // will start its own kitty instance with proper configuration
        #[cfg(feature = "testing")]
        {
            debug!("Testing mode enabled - skipping configuration checks");
            true
        }

        // In production, verify configuration is correct
        #[cfg(not(feature = "testing"))]
        {
            let check_config = self.check_configuration();
            if let Err(e) = check_config {
                warn!("Kitty configuration check failed: {}", e);
                return false;
            }

            true
        }
    }

    fn version(&self) -> Option<String> {
        // Run kitty --version to get version
        // Output format: "kitty 0.35.2" or "kitty 0.35.2 created by Kovid Goyal"
        // We extract only the numerical version part
        let mut probe = std::process::Command::new("kitty");
        probe.arg("--version");
        crate::utils::probe_output(probe).and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                let trimmed = version_str.trim();

                // Extract version number: find the token that starts with a digit
                trimmed
                    .split_whitespace()
                    .find(|s| s.chars().next().is_some_and(|c| c.is_numeric()))
                    .map(|s| s.to_string())
            } else {
                None
            }
        })
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "open_window", title = ?opts.title, focus = %opts.focus))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        info!("Opening new kitty window");
        // Create a new window/tab with the specified options
        let mut args = vec![
            "launch".to_string(),
            "--type".to_string(),
            "tab".to_string(),
        ];

        // Add title if specified
        if let Some(title) = opts.title {
            args.extend_from_slice(&["--title".to_string(), title.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["--cwd".to_string(), cwd.to_string_lossy().to_string()]);
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture the window ID
        let output = self.run_kitty_command(&args_str)?;
        let window_id = self.parse_window_id_from_output(&output)?;

        // Focus the window if requested
        if opts.focus {
            self.focus_window(&window_id)?;
        }

        Ok(window_id)
    }

    #[instrument(skip(self, opts, initial_cmd), fields(component = "ah_mux", operation = "split_pane", direction = ?dir, percent = ?percent, has_initial_cmd = %initial_cmd.is_some()))]
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        info!("Splitting kitty pane");

        let mut args = vec![
            "launch".to_string(),
            "--type".to_string(),
            "window".to_string(),
        ];

        let location = match dir {
            SplitDirection::Horizontal => "hsplit".to_string(),
            SplitDirection::Vertical => "vsplit".to_string(),
            SplitDirection::Auto => "hsplit".to_string(), // Fall back to horizontal split for now
        };
        debug!(direction = ?dir, location = %location, "Using explicit split direction");

        args.extend_from_slice(&["--location".to_string(), location]);

        // Note: kitty does not support --size option for splits
        // Split sizes are determined automatically by kitty's layout algorithm
        // The percent parameter is ignored for kitty
        if cfg!(debug_assertions) && percent.is_some() {
            warn!("kitty does not support custom split sizes, ignoring percent parameter");
            debug!("kitty does not support custom split sizes, ignoring percent parameter");
        }

        // Target the specific pane/window if specified, otherwise operate on current window
        if let Some(target_pane) = target {
            args.extend_from_slice(&["--match".to_string(), format!("id:{}", target_pane)]);
        } else if let Some(window_id) = window {
            args.extend_from_slice(&["--match".to_string(), format!("id:{}", window_id)]);
        }
        // If neither target nor window is specified, kitty will operate on the current window

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["--cwd".to_string(), cwd.to_string_lossy().to_string()]);
        }

        // The pane's environment travels in a launcher the pane runs (see
        // `crate::pane_env`), never as `NAME=VALUE` arguments (`--env`, or
        // `env(1)` words after `--`), which put every value on the `kitty @`
        // command line, where any local user can read it. (`--env` would also
        // change the value: kitty strips blanks from it and expands `$NAME`.)
        // With a command the launcher sets this process's PATH and the
        // pane's variables and execs `bash -c <cmd>` as an argv, the command
        // one word; without one it sets the variables and execs the user's
        // shell, which kitty would have started.
        // See: https://sw.kovidgoyal.net/kitty/launch/
        let launcher = match (
            initial_cmd,
            opts.env.filter(|env_vars| !env_vars.is_empty()),
        ) {
            (Some(cmd), env) => {
                let path = std::env::var("PATH").unwrap_or_default();
                Some(PaneEnvLauncher::create(
                    &path_then(&path, env),
                    &LaunchPlan {
                        before_exec: None,
                        exec: vec![
                            Word::Literal("bash".into()),
                            Word::Flag("-c"),
                            Word::Literal(cmd.into()),
                        ],
                    },
                )?)
            }
            (None, Some(env_vars)) => Some(PaneEnvLauncher::create(
                env_vars,
                &LaunchPlan {
                    before_exec: None,
                    exec: vec![Word::PaneShell],
                },
            )?),
            (None, None) => None,
        };

        // The program to start goes after the `--` separator, as documented
        // (https://sw.kovidgoyal.net/kitty/launch/): kitty starts those words
        // as an argv, with no shell, so it gets `sh <launcher>` and the
        // launcher execs the command line as one word given to `bash -c`.
        // We use --hold to keep the window open after the command completes, so the window
        // doesn't immediately close and can still receive focus/commands
        if initial_cmd.is_some() {
            args.push("--hold".to_string());
        }
        if let Some(launcher) = &launcher {
            args.push("--".to_string());
            args.extend(launcher.argv());
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture the pane ID. No argument carries an
        // environment value; the pane's variables are logged by name.
        debug!(
            args = ?sanitize_args_for_logging(&args_str),
            pane_env = ?opts.env.map(RedactedEnv),
            "Running kitty launch command for pane split"
        );
        // Dropping the launcher on an error path removes it.
        let output = self.run_kitty_command(&args_str)?;
        if let Some(launcher) = launcher {
            launcher.hand_over();
        }
        let pane_id = self.parse_pane_id_from_output(&output)?;

        info!(pane_id = %pane_id, "kitty pane split successfully");
        Ok(pane_id)
    }

    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError> {
        debug!(?pane, ?cmd, "run_command invoked");

        // The line typed into the pane's shell: the caller's command line as
        // is, after a `cd` to the working directory quoted as one word.
        let full_cmd = command_line_in_dir(opts.cwd, cmd);

        // Typed as printable ASCII only, so no key in the data reaches the
        // shell's line editor; \r is carriage return (Enter key).
        let text = format!("{}\r", typed_command_line(&full_cmd)?);

        std::thread::sleep(std::time::Duration::from_millis(100));

        // Typed as is, not decoded for escapes (see `send_text_as_is`).
        self.send_text_as_is(pane, &text)
    }

    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        // Send literal text to the pane, byte for byte (see `send_text_as_is`).
        // Note: kitty's send-text command sends the text as-is, without adding a newline
        // unless one is included in the text parameter itself
        self.send_text_as_is(pane, text)
    }

    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        let match_arg = format!("id:{}", window);
        self.run_kitty_command(&["focus-window", "--match", &match_arg])?;
        Ok(())
    }

    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        // In kitty, focusing a pane is the same as focusing its window
        self.focus_window(pane)
    }

    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        // We are interested in the focused pane in the focused tab
        match self.get_focused_pane_window_id() {
            Ok(window_id) if !window_id.is_empty() => {
                debug!(?window_id, "current_window: got from get_focused_window_id");
                return Ok(Some(window_id));
            }
            Err(e) => {
                debug!(?e, "current_window: get_focused_window_id failed");
            }
            _ => {
                debug!("current_window: get_focused_window_id returned empty");
            }
        }

        // Fallback: Try the KITTY_WINDOW_ID environment variable
        // This is set by kitty for all processes running inside it
        if let Ok(window_id) = std::env::var("KITTY_WINDOW_ID") {
            if !window_id.is_empty() {
                debug!(?window_id, "current_window: got from KITTY_WINDOW_ID env");
                return Ok(Some(window_id));
            }
        }

        debug!("current_window: no window found");
        Ok(None)
    }

    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        // In kitty, each pane is effectively a window, so the focused window ID
        // is the same as the focused pane ID
        self.current_window()
    }

    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        // Get detailed window info via list_windows_detailed which parses JSON from kitty @ ls
        let windows = self.list_windows_detailed()?;

        // Filter by title substring if specified
        let filtered: Vec<WindowId> = if let Some(substr) = title_substr {
            windows
                .into_iter()
                .filter(|(_, title)| title.contains(substr))
                .map(|(id, _)| id)
                .collect()
        } else {
            windows.into_iter().map(|(id, _)| id).collect()
        };

        Ok(filtered)
    }

    /// The kitty windows whose title is exactly `title`.
    fn list_windows_titled(&self, title: &str) -> Result<Vec<WindowId>, MuxError> {
        Ok(self
            .list_windows_detailed()?
            .into_iter()
            .filter(|(_, listed)| listed == title)
            .map(|(id, _)| id)
            .collect())
    }

    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // In kitty, each "pane" is actually a separate window, but we can treat
        // all windows as panes for compatibility. For now, return all windows.
        // This is a simplification - in a real implementation, we might need to
        // track which windows belong to which "logical" panes.
        self.list_windows(None)
    }
}

impl TestMultiplexer for KittyMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::process::Command;
        use std::time::Duration;

        // Check if kitty is available
        let mut probe = Command::new("kitty");
        probe.arg("--version");
        let version_check = crate::utils::probe_output(probe)?;
        if !version_check.status.success() {
            return None;
        }

        // For Kitty, we need to start a new OS window (which is like a session)
        // We'll use a socket path based on the session name
        let socket_path = format!("/tmp/kitty-test-{}.sock", name);

        // Remove any existing socket
        let _ = std::fs::remove_file(&socket_path);

        // Create a temporary config for this test session
        let config_dir = format!("/tmp/kitty-test-config-{}", name);
        if std::fs::create_dir_all(&config_dir).is_err() {
            return None;
        }

        let config_file = format!("{}/kitty.conf", config_dir);
        if std::fs::write(
            &config_file,
            format!(
                "allow_remote_control yes\nlisten_on unix:{}\nenabled_layouts splits\n",
                socket_path
            ),
        )
        .is_err()
        {
            return None;
        }

        // Start Kitty in detached/hidden mode
        let child = Command::new("kitty")
            .args([
                "--listen-on",
                &format!("unix:{}", socket_path),
                "--start-as=minimized",
                "--config",
                &config_file,
            ])
            .spawn();

        let mut child = match child {
            Ok(c) => c,
            Err(_) => return None,
        };

        let startup_deadline = std::time::Instant::now() + Duration::from_secs(10);
        let socket_ready = loop {
            if std::path::Path::new(&socket_path).exists() {
                let mut command = Command::new("kitty");
                command.args(["@", "--to", &format!("unix:{socket_path}"), "ls"]);
                if command_output_with_timeout(command, None, Duration::from_secs(1))
                    .map(|output| output.status.success())
                    .unwrap_or(false)
                {
                    break true;
                }
            }
            if child.try_wait().ok().flatten().is_some() {
                break false;
            }
            if std::time::Instant::now() >= startup_deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(100));
        };

        if socket_ready {
            let session_id = format!("{}::{}", name, socket_path);
            let env_vars = vec![(
                "KITTY_LISTEN_ON".to_string(),
                format!("unix:{}", socket_path),
            )];
            Some((session_id, env_vars))
        } else {
            // Socket verification failed - clean up the spawned process
            // to prevent resource leaks
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }

    fn stop_session(session_id: &str) {
        // session_id format: "name::socket_path"
        let parts: Vec<&str> = session_id.split("::").collect();
        if parts.len() < 2 {
            return;
        }

        let socket_path = parts[1];

        // Try to close all kitty windows via the socket.
        let mut close_command = std::process::Command::new("kitty");
        close_command.args([
            "@",
            "--to",
            &format!("unix:{}", socket_path),
            "close-window",
            "--all",
        ]);
        let _ = command_output_with_timeout(close_command, None, kitty_command_timeout());

        // Give it a moment to close
        std::thread::sleep(std::time::Duration::from_millis(500));

        // Clean up socket and config
        let _ = std::fs::remove_file(socket_path);
        if let Some(name) = parts.first() {
            let config_dir = format!("/tmp/kitty-test-config-{}", name);
            let _ = std::fs::remove_dir_all(config_dir);
        }
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use ci_skip_tracker::{record_skipped_test, skip_in_ci, skip_void};
    use std::path::Path;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    // Global test Kitty instance and its worktree-scoped socket path.
    static TEST_KITTY: Mutex<Option<std::process::Child>> = Mutex::new(None);
    static TEST_KITTY_SOCKET: Mutex<Option<String>> = Mutex::new(None);

    #[cfg(not(windows))]
    fn unique_test_log_path(test_name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ah-mux-kitty-{}-{}-{}.log",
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
            "#!/bin/sh\nprintf fake-kitty-started\nsleep 5\n",
        )
        .expect("write fake kitty");
    }

    /// Return the worktree-scoped socket path for the test kitty instance.
    /// Panics if `start_test_kitty()` hasn't been called yet.
    fn test_kitty_socket() -> String {
        TEST_KITTY_SOCKET
            .lock()
            .unwrap()
            .clone()
            .expect("start_test_kitty() must be called first")
    }

    /// Compute a short hash of the git worktree root to isolate concurrent
    /// test runs in different worktrees (same mechanism as `DaemonPaths` in
    /// `ah-domain-types`).  Falls back to the PID when not inside a repo.
    fn worktree_test_suffix() -> String {
        if let Ok(output) = std::process::Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .reliable_output()
        {
            if output.status.success() {
                let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                root.hash(&mut h);
                return format!("{:08x}", h.finish() as u32);
            }
        }
        format!("pid-{}", std::process::id())
    }

    /// Helper struct to manage test HOME directory and automatic cleanup
    struct TestHomeGuard {
        _temp_dir: tempfile::TempDir,
        original_home: Option<String>,
    }

    impl Drop for TestHomeGuard {
        fn drop(&mut self) {
            // Restore original HOME when the guard is dropped
            if let Some(home) = &self.original_home {
                std::env::set_var("HOME", home);
            } else {
                std::env::remove_var("HOME");
            }
        }
    }

    /// Create a temporary HOME directory with a kitty config file
    ///
    /// # Arguments
    /// * `config_content` - The content to write to kitty.conf
    ///
    /// # Returns
    /// A guard that will restore the original HOME when dropped
    fn setup_test_home_with_config(config_content: &str) -> TestHomeGuard {
        use std::env;
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory to act as HOME
        let temp_dir = TempDir::new().unwrap();
        let temp_home = temp_dir.path();

        // Create the .config/kitty directory structure
        let config_dir = temp_home.join(".config").join("kitty");
        fs::create_dir_all(&config_dir).unwrap();

        // Write the config file
        let config_path = config_dir.join("kitty.conf");
        fs::write(&config_path, config_content).unwrap();

        // Set the HOME environment variable to our temp directory
        let original_home = env::var("HOME").ok();
        env::set_var("HOME", temp_home);

        TestHomeGuard {
            _temp_dir: temp_dir,
            original_home,
        }
    }

    /// Create a temporary HOME directory without a config file
    ///
    /// # Returns
    /// A guard that will restore the original HOME when dropped
    fn setup_test_home_without_config() -> TestHomeGuard {
        use std::env;
        use tempfile::TempDir;

        // Create a temporary directory to act as HOME (without creating config file)
        let temp_dir = TempDir::new().unwrap();
        let temp_home = temp_dir.path();

        // Set the HOME environment variable to our temp directory
        let original_home = env::var("HOME").ok();
        env::set_var("HOME", temp_home);

        TestHomeGuard {
            _temp_dir: temp_dir,
            original_home,
        }
    }

    /// The file in which a test process records the kitty it started, as
    /// `<pid> <start time>`: the kitty leads a process group of its own, so
    /// the PID is also the group's ID.
    fn test_kitty_record(config_dir: &str) -> String {
        format!("{config_dir}/kitty.pid")
    }

    /// `pid`'s start time as `ps -o lstart=` prints it, or `None` if no such
    /// process runs.
    fn process_start_time(pid: u32) -> Option<String> {
        use ah_process_output::ReliableOutput;
        let output = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .reliable_output()
            .ok()?;
        let started = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (output.status.success() && !started.is_empty()).then_some(started)
    }

    /// Stop a test kitty an earlier test process with the same socket left
    /// behind, and remove the stale socket.
    ///
    /// When nextest kills a timed-out test process, the `KittyCleanupGuard`
    /// Drop never runs and the kitty subprocess leaks. Only the kitty that
    /// process recorded (see [`test_kitty_record`]) is stopped, and only
    /// while its PID still has the recorded start time, so a PID reused since
    /// is never signalled. Nothing is killed by name or command-line pattern
    /// (this used to `pkill -f "kitty --listen-on unix:<socket>"`): a test
    /// kills only the PIDs it started.
    fn stop_recorded_test_kitty(config_dir: &str, socket_path: &str) {
        let record = test_kitty_record(config_dir);
        if let Ok(text) = std::fs::read_to_string(&record) {
            let recorded = text
                .trim()
                .split_once(' ')
                .and_then(|(pid, started)| Some((pid.parse::<u32>().ok()?, started.to_string())));
            if let Some((pid, started)) = recorded {
                let group = libc::pid_t::try_from(pid).unwrap_or(0);
                if group > 1 && process_start_time(pid).as_deref() == Some(started.as_str()) {
                    // SAFETY: plain syscall on the group the recorded kitty
                    // leads, which was just checked to still be that kitty.
                    unsafe {
                        libc::kill(-group, libc::SIGTERM);
                    }
                    tracing::debug!(pid, "Stopped a stale kitty test instance");
                    // Brief pause so the killed process releases the socket.
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
            let _ = std::fs::remove_file(&record);
        }
        let _ = std::fs::remove_file(socket_path);
    }

    fn test_kitty_socket_ready(socket_path: &str, timeout: Duration) -> bool {
        let mut command = std::process::Command::new("kitty");
        command.args(["@", "--to", &format!("unix:{socket_path}"), "ls"]);
        match command_output_with_timeout(command, None, timeout) {
            Ok(output) => {
                if !output.status.success() {
                    tracing::debug!(
                        socket = socket_path,
                        status = ?output.status,
                        stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                        "Kitty test socket readiness probe failed"
                    );
                }
                output.status.success()
            }
            Err(error) => {
                tracing::debug!(
                    socket = socket_path,
                    error = %error,
                    "Kitty test socket readiness probe did not complete"
                );
                false
            }
        }
    }

    fn start_test_kitty() -> Result<(), Box<dyn std::error::Error>> {
        // Kitty requires a GUI session to start (even in hidden mode) on Linux.
        // Skip remote-control tests when no display server is available.
        if cfg!(target_os = "linux")
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            return Err(
                "Kitty integration tests require a GUI session (DISPLAY or WAYLAND_DISPLAY)".into(),
            );
        }

        let mut kitty_guard = TEST_KITTY.lock().unwrap();
        if kitty_guard.is_some() {
            return Ok(()); // Already started
        }

        // Use PID-scoped paths so each parallel test process gets its own
        // kitty instance and remote-control socket.  We still mix in the
        // worktree suffix so the socket path encodes both pieces of context
        // and stale instances from a previous run (matching by socket path)
        // are easy to spot.  Each `#[test]` runs as its own nextest process
        // invocation, so a per-PID socket is per-test isolation.
        let suffix = format!("{}-{}", worktree_test_suffix(), std::process::id());
        let socket_path = format!("/tmp/kitty-ah-test-{}.sock", suffix);
        let config_dir = format!("/tmp/kitty-test-config-{}", suffix);

        // Stop a stale kitty a previous test process with this exact socket
        // recorded (same PID is unlikely, but a killed run leaves its debris).
        stop_recorded_test_kitty(&config_dir, &socket_path);

        // Create a temporary config directory with remote control enabled
        std::fs::create_dir_all(&config_dir)?;
        let config_file = format!("{}/kitty.conf", config_dir);
        std::fs::write(
            &config_file,
            format!(
                "allow_remote_control yes\nlisten_on unix:{}\nenabled_layouts splits\n",
                socket_path
            ),
        )?;

        // Try to start Kitty in hidden mode with custom config directory
        tracing::debug!(socket=?socket_path, config=?config_file, "Attempting to start Kitty");
        let stdout_log = format!("{config_dir}/stdout.log");
        let stderr_log = format!("{config_dir}/stderr.log");
        let stdout_file = std::fs::File::create(&stdout_log)?;
        let stderr_file = std::fs::File::create(&stderr_log)?;
        let mut kitty = std::process::Command::new("kitty");
        kitty
            .args([
                "--listen-on",
                &format!("unix:{}", socket_path),
                "--start-as=hidden",
                "--config",
                &config_file,
            ])
            .env("KITTY_CONFIG_DIRECTORY", &config_dir)
            .stdout(std::process::Stdio::from(stdout_file))
            .stderr(std::process::Stdio::from(stderr_file));
        // A process group of its own, so the cleanup stops kitty and whatever
        // it started, by the group this test created.
        std::os::unix::process::CommandExt::process_group(&mut kitty, 0);
        let mut child = match kitty.spawn() {
            Ok(child) => {
                tracing::debug!(pid=?child.id(), "Kitty spawned successfully");
                if let Some(started) = process_start_time(child.id()) {
                    let _ = std::fs::write(
                        test_kitty_record(&config_dir),
                        format!("{} {started}", child.id()),
                    );
                }
                child
            }
            Err(e) => {
                tracing::error!(error=%e, "Failed to spawn Kitty");
                return Err(format!("Failed to spawn Kitty: {}", e).into());
            }
        };

        let startup_deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    tracing::error!(status=?status, "Kitty exited unexpectedly");
                    return Err(format!("Kitty exited immediately with status: {}", status).into());
                }
                Ok(None) => {
                    if std::path::Path::new(&socket_path).exists()
                        && test_kitty_socket_ready(&socket_path, Duration::from_secs(1))
                    {
                        tracing::debug!(socket=?socket_path, "Socket ready; Kitty setup successful");
                        break;
                    }
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(format!("Failed to check Kitty status: {}", e).into());
                }
            }

            if std::time::Instant::now() >= startup_deadline {
                tracing::error!(socket=?socket_path, "Kitty remote-control socket was not created");
                let _ = child.kill();
                let _ = child.wait();
                let stdout = std::fs::read_to_string(&stdout_log).unwrap_or_default();
                let stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
                return Err(format!(
                    "Kitty started but failed to create a responsive remote-control socket at {socket_path}; stdout: {}; stderr: {}",
                    stdout.trim(),
                    stderr.trim()
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        // Export the test override so any code that uses `kitty_command()`
        // (or `resolve_kitty_socket_path()`) talks to the per-test instance.
        std::env::set_var("KITTY_TEST_LISTEN_ON", &socket_path);
        std::env::set_var("KITTY_LISTEN_ON", format!("unix:{socket_path}"));
        *TEST_KITTY_SOCKET.lock().unwrap() = Some(socket_path);
        *kitty_guard = Some(child);
        Ok(())
    }

    fn start_test_kitty_or_skip() -> Option<String> {
        match start_test_kitty() {
            Ok(()) => Some(test_kitty_socket()),
            Err(error) => {
                let reason = format!("Kitty remote-control test instance unavailable: {error}");
                let test_name = ci_skip_tracker::current_test_name();
                tracing::warn!(test = %test_name, reason = %reason, "Skipping Kitty integration test");
                record_skipped_test(&test_name, &reason);
                None
            }
        }
    }

    /// Stop the test Kitty instance
    #[cfg(all(test, not(windows)))]
    fn stop_test_kitty() {
        let socket_path = TEST_KITTY_SOCKET.lock().unwrap().take();

        if let Some(socket_path) = &socket_path {
            let mut close_command = std::process::Command::new("kitty");
            close_command.args([
                "@",
                "--to",
                &format!("unix:{socket_path}"),
                "close-window",
                "--all",
            ]);
            let _ = command_output_with_timeout(close_command, None, Duration::from_secs(2));
        }

        let mut kitty_guard = TEST_KITTY.lock().unwrap();
        if let Some(mut child) = kitty_guard.take() {
            // The process group kitty leads (spawned with `process_group(0)`):
            // kitty and whatever it started. Safe while `child` is unreaped,
            // since its PID, and so the group's ID, cannot name another
            // process yet.
            if let Ok(group) = libc::pid_t::try_from(child.id()) {
                // SAFETY: plain syscall on the group this test created.
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Ok(None) | Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }

        // Clean up the per-test socket, kitty record and config directory.
        let suffix = format!("{}-{}", worktree_test_suffix(), std::process::id());
        let config_dir = format!("/tmp/kitty-test-config-{}", suffix);
        if let Some(socket_path) = socket_path {
            stop_recorded_test_kitty(&config_dir, &socket_path);
        }
        let _ = std::fs::remove_dir_all(config_dir);

        std::env::remove_var("KITTY_TEST_LISTEN_ON");
        std::env::remove_var("KITTY_LISTEN_ON");
    }

    struct KittyCleanupGuard;

    impl Drop for KittyCleanupGuard {
        fn drop(&mut self) {
            stop_test_kitty();
        }
    }

    /// Verifies kitty remote-control calls terminate hung CLI processes instead
    /// of waiting for the outer test timeout.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn test_run_kitty_command_times_out_hung_remote_control_process() {
        let log_path = unique_test_log_path("hung-remote-control-timeout");
        std::fs::write(&log_path, "starting hung kitty timeout regression test\n")
            .expect("write test log");

        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let fake_kitty = temp_dir.path().join("kitty");
        write_sleeping_executable(&fake_kitty);

        let kitty = KittyMultiplexer::with_socket_path("/tmp/unused-kitty-test.sock".to_string());
        let started = std::time::Instant::now();
        let result = kitty.run_kitty_program_command(
            fake_kitty.as_os_str(),
            &["ls"],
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
                "expected CommandFailed timeout from hung kitty command; {}",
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
            "hung kitty remote-control command was not bounded ({elapsed:?}); {}",
            log_status(&log_path)
        );
    }

    /// Verifies KittyMultiplexer can be created with various socket configurations.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_kitty_multiplexer_creation() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Set up a test environment with proper kitty configuration
        let test_config = "# Test kitty configuration\nallow_remote_control yes\nenabled_layouts splits\nlisten_on unix:/tmp/kitty-ah.sock\n";
        let _guard = setup_test_home_with_config(test_config);

        if !KittyMultiplexer::default().is_available() {
            skip_void!("kitty binary not available");
        }

        {
            let kitty = KittyMultiplexer::new().unwrap();
            assert_eq!(kitty.id(), "kitty");
            assert_eq!(kitty.socket_path, std::env::var("KITTY_LISTEN_ON").ok());
        }

        {
            std::env::set_var("KITTY_LISTEN_ON", "/tmp/test-kitty-ah.sock");
            let kitty = KittyMultiplexer::new().unwrap();
            assert_eq!(kitty.id(), "kitty");
            assert_eq!(kitty.socket_path, std::env::var("KITTY_LISTEN_ON").ok());
        }

        {
            let test_socket = "/tmp/test-kitty-ah.sock".to_string();
            let kitty = KittyMultiplexer::with_socket_path(test_socket.clone());
            assert_eq!(kitty.id(), "kitty");
            assert_eq!(kitty.socket_path.unwrap(), test_socket);
        }
    }

    /// Verifies configuration checking collects all errors, not just the first.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_check_configuration_collects_multiple_errors() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Set up test environment with incomplete kitty configuration
        // (missing remote control and socket settings)
        let incomplete_config = "# Incomplete kitty configuration\n# Missing: allow_remote_control yes\n# Missing: listen_on unix:/tmp/kitty-ah.sock\n# Has only layout setting\nenabled_layouts splits\n";
        let _guard = setup_test_home_with_config(incomplete_config);

        let kitty = KittyMultiplexer::default();

        // Check configuration should collect all issues, not just the first one
        let result = kitty.check_configuration();

        match result {
            Err(MuxError::ConfigurationError(error_msg)) => {
                if error_msg.contains("not installed") {
                    skip_void!("kitty binary not available");
                }
                // The error message should contain all the configuration issues
                assert!(
                    error_msg.contains("Remote control"),
                    "Error should mention remote control issue: {}",
                    error_msg
                );
                assert!(
                    error_msg.contains("Socket listening"),
                    "Error should mention socket issue: {}",
                    error_msg
                );
                // Layout splitting should NOT be mentioned since it's properly configured
                assert!(
                    !error_msg.contains("Layout splitting"),
                    "Error should not mention layout splitting since it's configured: {}",
                    error_msg
                );

                // Verify the error message provides helpful configuration guidance
                assert!(
                    error_msg.contains("allow_remote_control yes"),
                    "Error should include configuration guidance: {}",
                    error_msg
                );
                assert!(
                    error_msg.contains("listen_on unix:/tmp/kitty-ah.sock"),
                    "Error should include socket configuration guidance: {}",
                    error_msg
                );
            }
            Err(other_error) => panic!("Expected ConfigurationError, got: {:?}", other_error),
            Ok(()) => panic!("Expected configuration errors but check passed"),
        }
    }

    /// Verifies configuration check passes with a complete valid configuration.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_check_configuration_with_complete_config() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Set up test environment with complete kitty configuration
        let complete_config = "# Complete kitty configuration\nallow_remote_control yes\nlisten_on unix:/tmp/kitty-ah.sock\nenabled_layouts splits\n";
        let _guard = setup_test_home_with_config(complete_config);

        let kitty = KittyMultiplexer::default();

        // With complete configuration, check should pass (assuming kitty is installed)
        let result = kitty.check_configuration();

        match result {
            Ok(()) => {
                // Configuration check passed as expected
            }
            Err(MuxError::ConfigurationError(error_msg)) => {
                // If kitty is not installed, that's expected, but the error should only mention installation
                if !error_msg.contains("not installed") {
                    panic!(
                        "Unexpected configuration error with complete config: {}",
                        error_msg
                    );
                }
            }
            Err(other_error) => panic!("Unexpected error type: {:?}", other_error),
        }
    }

    /// Verifies configuration checking handles missing config file gracefully.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_check_configuration_without_config_file() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Set up test environment without any configuration file
        let _guard = setup_test_home_without_config();

        let kitty = KittyMultiplexer::default();

        // Without any config file, should collect all configuration issues
        let result = kitty.check_configuration();

        match result {
            Err(MuxError::ConfigurationError(error_msg)) => {
                if error_msg.contains("not installed") {
                    skip_void!("kitty binary not available");
                }
                // Should mention all missing configuration items
                assert!(
                    error_msg.contains("Remote control") || error_msg.contains("not installed"),
                    "Error should mention remote control or installation: {}",
                    error_msg
                );
                // The error should provide helpful guidance about all required settings
                assert!(
                    error_msg.contains("allow_remote_control yes"),
                    "Error should include remote control configuration guidance: {}",
                    error_msg
                );
                assert!(
                    error_msg.contains("listen_on unix:/tmp/kitty-ah.sock"),
                    "Error should include socket configuration guidance: {}",
                    error_msg
                );
                assert!(
                    error_msg.contains("enabled_layouts splits"),
                    "Error should include layout configuration guidance: {}",
                    error_msg
                );
            }
            Err(other_error) => panic!("Expected ConfigurationError, got: {:?}", other_error),
            Ok(()) => panic!("Expected configuration errors but check passed"),
        }
    }

    /// Verifies that a test kitty instance can be started and stopped.
    #[test]
    #[serial_test::file_serial]

    fn test_start_kitty_instance() {
        tracing::debug!("Testing start_test_kitty function");
        match start_test_kitty() {
            Ok(()) => tracing::debug!("start_test_kitty succeeded"),
            Err(e) => tracing::error!(error=%e, "start_test_kitty failed"),
        }
        stop_test_kitty();
    }

    // #[test]
    // fn test_kitty_with_custom_socket() {
    //     let socket_path = "/tmp/test-kitty.sock".to_string();
    //     let kitty = KittyMultiplexer::with_socket_path(socket_path.clone());
    //     assert_eq!(kitty.socket_path, Some(socket_path));
    // }

    /// Verifies window ID parsing from kitty command output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_window_id() {
        let kitty = KittyMultiplexer::default();

        // Test valid window ID
        let result = kitty.parse_window_id_from_output("42\n");
        assert_eq!(result.unwrap(), "42");

        // Test empty output (should fail)
        let result = kitty.parse_window_id_from_output("");
        assert!(result.is_err());
    }

    /// Verifies pane ID parsing from kitty command output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_pane_id() {
        let kitty = KittyMultiplexer::default();

        // Test valid pane ID (same as window ID in kitty)
        let result = kitty.parse_pane_id_from_output("42\n");
        assert_eq!(result.unwrap(), "42");

        // Test empty output (should fail)
        let result = kitty.parse_pane_id_from_output("");
        assert!(result.is_err());
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_window_with_title_and_cwd() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::info!("Skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        let opts = WindowOptions {
            env: None,
            title: Some("my-test-window-001"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = match kitty.open_window(&opts) {
            Ok(window_id) => window_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error opening window: {:?}", e),
        };

        // Verify the window ID is numeric
        assert!(window_id.parse::<u32>().is_ok());

        // Verify the window actually exists in kitty
        let exists = match kitty.window_exists(&window_id) {
            Ok(exists) => exists,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error checking window existence: {:?}", e),
        };
        assert!(exists, "Window {} should exist after creation", window_id);

        // Verify the window has the correct title
        let title = match kitty.get_window_title(window_id.clone()) {
            Ok(title) => title,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error getting window title: {:?}", e),
        };
        assert_eq!(
            title, "my-test-window-001",
            "Window should have the correct title"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_open_window_focus() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::info!("Skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        let opts = WindowOptions {
            env: None,
            title: Some("focus-test-002"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: true, // Should focus the window
            init_command: None,
        };

        // This will open new tab and focus it
        let window_id = match kitty.open_window(&opts) {
            Ok(window_id) => window_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error opening window: {:?}", e),
        };
        // Verify the window was created
        let exists = match kitty.window_exists(&window_id) {
            Ok(exists) => exists,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error checking window existence: {:?}", e),
        };
        assert!(exists);

        // Verify the window is now focused
        let focused_id = match kitty.get_focused_tab_window_id() {
            Ok(focused_id) => focused_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error reading focused tab: {:?}", e),
        };
        assert_eq!(
            focused_id, window_id,
            "Window {} should be focused after creation with focus=true",
            window_id
        );

        let current_window = match kitty.current_window() {
            Ok(current_window) => current_window,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error reading current window: {:?}", e),
        };
        assert_eq!(
            current_window,
            Some(window_id),
            "Window should be focused after creation with focus=true",
        );
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::info!("Skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        // Get initial window count
        let initial_windows = kitty.list_windows_detailed().unwrap_or_default();
        let initial_count = initial_windows.len();

        // Create a window to split from
        let window_opts = WindowOptions {
            env: None,
            title: Some("split-test-003"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = match kitty.open_window(&window_opts) {
            Ok(window_id) => window_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error opening window: {:?}", e),
        };
        // Verify window was created
        let exists = match kitty.window_exists(&window_id) {
            Ok(exists) => exists,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error checking window existence: {:?}", e),
        };
        assert!(exists);

        // Now try to split it horizontally
        let horizontal_split_pane_id = match kitty.split_pane(
            Some(&window_id),
            Some(&window_id), // In kitty, panes are windows, so use window_id as pane_id
            SplitDirection::Horizontal,
            Some(60),
            &CommandOptions::default(),
            None,
        ) {
            Ok(pane_id) => pane_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error splitting pane: {:?}", e),
        };

        // Verify the new pane ID is numeric and different
        assert!(horizontal_split_pane_id.parse::<u32>().is_ok());
        assert_ne!(horizontal_split_pane_id, window_id);

        // Verify the new window actually exists
        let horizontal_exists = match kitty.window_exists(&horizontal_split_pane_id) {
            Ok(exists) => exists,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error checking window existence: {:?}", e),
        };
        assert!(
            horizontal_exists,
            "New pane window {} should exist after split",
            horizontal_split_pane_id
        );

        // Now try to split it vertically
        let vertical_split_pane_id = match kitty.split_pane(
            Some(&window_id),
            Some(&window_id),
            SplitDirection::Vertical,
            Some(70),
            &CommandOptions::default(),
            None,
        ) {
            Ok(pane_id) => pane_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error splitting pane: {:?}", e),
        };

        // Verify the new pane ID is numeric and different
        assert!(vertical_split_pane_id.parse::<u32>().is_ok());
        assert_ne!(vertical_split_pane_id, horizontal_split_pane_id);

        // Verify the new window actually exists
        let vertical_exists = match kitty.window_exists(&vertical_split_pane_id) {
            Ok(exists) => exists,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error checking window existence: {:?}", e),
        };
        assert!(
            vertical_exists,
            "New pane window {} should exist after split",
            vertical_split_pane_id
        );

        // Verify we now have more windows
        let final_windows = kitty.list_windows_detailed().unwrap_or_default();
        assert!(
            final_windows.len() > initial_count,
            "Should have more than {} windows after split, got {}",
            initial_count,
            final_windows.len()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_split_pane_with_initial_command() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::info!("Skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        let window_opts = WindowOptions {
            env: None,
            title: Some("split-cmd-test"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_id = match kitty.open_window(&window_opts) {
            Ok(window_id) => window_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error opening window: {:?}", e),
        };
        // Split with initial command that should keep the pane alive
        let new_pane_id = match kitty.split_pane(
            Some(&window_id),
            Some(&window_id),
            SplitDirection::Horizontal,
            None,
            &CommandOptions::default(),
            Some("sleep 1"), // Short sleep to test command execution
        ) {
            Ok(pane_id) => pane_id,
            Err(MuxError::CommandFailed(_)) => return,
            Err(e) => panic!("Unexpected error splitting pane: {:?}", e),
        };

        assert!(new_pane_id.parse::<u32>().is_ok());
        assert_ne!(new_pane_id, window_id);
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_run_command_and_send_text() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::info!("Skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        let window_opts = WindowOptions {
            env: None,
            title: Some("cmd-text-test"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_result = kitty.open_window(&window_opts);
        match window_result {
            Ok(window_id) => {
                // Test run_command
                let cmd_result =
                    kitty.run_command(&window_id, "echo 'hello world'", &CommandOptions::default());
                match cmd_result {
                    Ok(()) => {
                        // Command executed successfully
                        thread::sleep(Duration::from_millis(100));
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                    }
                    Err(e) => panic!("Unexpected error running command: {:?}", e),
                }

                // Test send_text
                let text_result = kitty.send_text(&window_id, "some input text");
                match text_result {
                    Ok(()) => {
                        // Text sent successfully
                        thread::sleep(Duration::from_millis(100));
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                    }
                    Err(e) => panic!("Unexpected error sending text: {:?}", e),
                }

                // Verify window still exists (if we can list windows)
                let list_result = kitty.list_windows(Some("cmd-text-test"));
                match list_result {
                    Ok(windows) => {
                        // Should find our test window
                        assert!(windows.iter().any(|w| w.parse::<u32>().is_ok()));
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                    }
                    Err(e) => panic!("Unexpected error listing windows: {:?}", e),
                }
            }
            Err(MuxError::CommandFailed(_)) => {
                // Can't test commands if we can't create windows
            }
            Err(e) => panic!("Unexpected error creating window: {:?}", e),
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_focus_window_and_pane() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::warn!("skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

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

        let window1_result = kitty.open_window(&window_opts1);
        let window2_result = kitty.open_window(&window_opts2);

        match (window1_result, window2_result) {
            (Ok(window1), Ok(window2)) => {
                // Test window focusing - focus window1 first
                let focus1_result = kitty.focus_window(&window1);
                match focus1_result {
                    Ok(()) => {
                        // Verify window1 is now focused
                        let focused_id = kitty.current_window().unwrap_or_default();
                        assert_eq!(
                            focused_id,
                            Some(window1.clone()),
                            "Window {} should be focused after focus_window call",
                            window1
                        );
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                        return;
                    }
                    Err(e) => panic!("Unexpected error focusing window1: {:?}", e),
                }

                // Now focus window2
                let focus2_result = kitty.focus_window(&window2);
                match focus2_result {
                    Ok(()) => {
                        // Verify window2 is now focused
                        let focused_id = kitty.current_window().unwrap_or_default();
                        assert_eq!(
                            focused_id,
                            Some(window2.clone()),
                            "Window {} should be focused after focus_window call",
                            window2
                        );
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                    }
                    Err(e) => panic!("Unexpected error focusing window2: {:?}", e),
                }

                // Test pane focusing (same as window focusing in kitty) - focus back to window1
                let pane_focus_result = kitty.focus_pane(&window1);
                match pane_focus_result {
                    Ok(()) => {
                        // Verify window1 is focused again
                        let focused_id = kitty.current_window().unwrap_or_default();
                        assert_eq!(
                            focused_id,
                            Some(window1.clone()),
                            "Pane/window {} should be focused after focus_pane call",
                            window1
                        );
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                    }
                    Err(e) => panic!("Unexpected error focusing pane: {:?}", e),
                }
            }
            _ => {
                // Can't test focusing if we can't create windows
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_list_windows_filtering() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::warn!("skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        // Create test windows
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

        let mut created_windows = Vec::new();
        for opts in window_opts {
            match kitty.open_window(&opts) {
                Ok(window_id) => {
                    created_windows.push(window_id);
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Skip if remote control not available
                    return;
                }
                Err(e) => panic!("Unexpected error creating window: {:?}", e),
            }
        }

        // Give windows time to be created
        thread::sleep(Duration::from_millis(200));

        // List all windows
        let all_windows_result = kitty.list_windows(None);
        match all_windows_result {
            Ok(all_windows) => {
                assert!(!all_windows.is_empty());
                // All window IDs should be numeric
                for window in &all_windows {
                    assert!(window.parse::<u32>().is_ok());
                }
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when remote control fails
                return;
            }
            Err(e) => panic!("Unexpected error listing all windows: {:?}", e),
        }

        // Filter by "alpha"
        let alpha_windows_result = kitty.list_windows(Some("alpha"));
        match alpha_windows_result {
            Ok(alpha_windows) => {
                // Should find at least the alpha windows we created
                assert!(!alpha_windows.is_empty());
                for window in &alpha_windows {
                    assert!(window.parse::<u32>().is_ok());
                }
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when remote control fails
            }
            Err(e) => panic!("Unexpected error listing alpha windows: {:?}", e),
        }

        // Filter by "beta"
        let beta_windows_result = kitty.list_windows(Some("beta"));
        match beta_windows_result {
            Ok(beta_windows) => {
                assert!(!beta_windows.is_empty());
                for window in &beta_windows {
                    assert!(window.parse::<u32>().is_ok());
                }
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when remote control fails
            }
            Err(e) => panic!("Unexpected error listing beta windows: {:?}", e),
        }

        // Filter by non-existent title
        let none_windows_result = kitty.list_windows(Some("nonexistent"));
        match none_windows_result {
            Ok(none_windows) => {
                // Should be empty or not contain our test windows
                assert!(
                    none_windows.is_empty()
                        || !none_windows.iter().any(|w| created_windows.contains(w))
                );
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when remote control fails
            }
            Err(e) => panic!("Unexpected error listing nonexistent windows: {:?}", e),
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_error_handling_invalid_window() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::warn!("skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);
        // Try to focus a non-existent window
        let invalid_window = "99999".to_string();
        let result = kitty.focus_window(&invalid_window);
        // Should either succeed (if window exists) or fail gracefully
        match result {
            Ok(()) => {
                // Window might exist
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when window doesn't exist or remote control fails
            }
            Err(e) => panic!("Unexpected error: {:?}", e),
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_error_handling_invalid_pane() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::warn!("skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        // Try to focus a non-existent pane
        let invalid_pane = "99999".to_string();
        let result = kitty.focus_pane(&invalid_pane);
        match result {
            Ok(()) => {
                // Pane might exist
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when pane doesn't exist or remote control fails
            }
            Err(e) => panic!("Unexpected error: {:?}", e),
        }

        // Try to send text to non-existent pane
        let result = kitty.send_text(&invalid_pane, "test");
        match result {
            Ok(()) => {
                // Pane might exist
            }
            Err(MuxError::CommandFailed(_)) => {
                // Expected when pane doesn't exist or remote control fails
            }
            Err(e) => panic!("Unexpected error: {:?}", e),
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_complex_layout_creation() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Skip kitty tests in CI environments where kitty remote control is not available
        if std::env::var("CI").is_ok() {
            tracing::warn!("skipping kitty test in CI environment");
            return;
        }

        let Some(socket_path) = start_test_kitty_or_skip() else {
            return;
        };
        let _cleanup = KittyCleanupGuard;
        let kitty = KittyMultiplexer::with_socket_path(socket_path);

        // Get initial window count
        let initial_windows = kitty.list_windows_detailed().unwrap_or_default();
        let initial_count = initial_windows.len();

        // Create a main window
        let window_opts = WindowOptions {
            env: None,
            title: Some("complex-layout-008"),
            cwd: Some(Path::new("/tmp")),
            profile: None,
            focus: false,
            init_command: None,
        };

        let window_result = kitty.open_window(&window_opts);
        match window_result {
            Ok(window_id) => {
                // Verify main window was created
                assert!(kitty.window_exists(&window_id).unwrap_or(false));
                assert_eq!(
                    kitty.get_window_title(window_id.clone()).unwrap_or_default(),
                    "complex-layout-008"
                );

                // Create a 3-"pane" layout: editor (left), agent (top-right), logs (bottom-right)
                // In kitty terms, this means creating separate windows positioned relative to each other

                // Create agent pane (top-right of main window)
                let agent_result = kitty.split_pane(
                    Some(&window_id),
                    Some(&window_id),
                    SplitDirection::Horizontal,
                    Some(70), // 70% for editor (main window)
                    &CommandOptions::default(),
                    None,
                );

                match agent_result {
                    Ok(agent_pane) => {
                        // Verify agent pane was created
                        assert!(kitty.window_exists(&agent_pane).unwrap_or(false));
                        assert_ne!(agent_pane, window_id);

                        // Create logs pane (bottom-right, split from agent pane)
                        let logs_result = kitty.split_pane(
                            Some(&window_id),
                            Some(&agent_pane),
                            SplitDirection::Vertical,
                            Some(60), // 60% for agent, 40% for logs
                            &CommandOptions::default(),
                            None,
                        );

                        match logs_result {
                            Ok(logs_pane) => {
                                // Verify logs pane was created
                                assert!(kitty.window_exists(&logs_pane).unwrap_or(false));
                                assert_ne!(logs_pane, window_id);
                                assert_ne!(logs_pane, agent_pane);

                                // Give panes time to be created and verify final state
                                thread::sleep(Duration::from_millis(200));

                                // Verify all "panes" (windows) exist
                                let all_panes_result = kitty.list_panes(&window_id);
                                match all_panes_result {
                                    Ok(all_panes) => {
                                        assert!(!all_panes.is_empty());
                                        // Should contain our main window and created panes
                                        assert!(all_panes.contains(&window_id));
                                        assert!(all_panes.contains(&agent_pane));
                                        assert!(all_panes.contains(&logs_pane));
                                    }
                                    Err(MuxError::CommandFailed(_)) => {
                                        // Expected when remote control fails
                                        return;
                                    }
                                    Err(e) => panic!("Unexpected error listing panes: {:?}", e),
                                }

                                // Verify we have the expected number of windows
                                let final_windows =
                                    kitty.list_windows_detailed().unwrap_or_default();
                                assert!(
                                    final_windows.len() >= initial_count + 2,
                                    "Should have at least {} windows after creating 2 splits, got {}",
                                    initial_count + 2,
                                    final_windows.len()
                                );

                                // Test focusing different panes and verify focus changes
                                let _ = kitty.focus_window(&window_id);
                                let focused = kitty.current_window().unwrap_or_default();
                                assert_eq!(focused, Some(window_id));

                                let _ = kitty.focus_pane(&agent_pane);
                                let focused = kitty.current_window().unwrap_or_default();
                                assert_eq!(focused, Some(agent_pane));

                                let _ = kitty.focus_pane(&logs_pane);
                                let focused = kitty.current_window().unwrap_or_default();
                                assert_eq!(focused, Some(logs_pane));
                            }
                            Err(MuxError::CommandFailed(_)) => {
                                // Expected when remote control fails
                            }
                            Err(e) => panic!("Unexpected error creating logs pane: {:?}", e),
                        }
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Expected when remote control fails
                    }
                    Err(e) => panic!("Unexpected error creating agent pane: {:?}", e),
                }
            }
            Err(MuxError::CommandFailed(_)) => {
                // Can't test complex layout if we can't create windows
            }
            Err(e) => panic!("Unexpected error creating main window: {:?}", e),
        }
    }

    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_read_default_config() {
        let _env = crate::test_env::EnvSnapshot::take();
        let test_config = "# Test kitty configuration\nallow_remote_control yes\nlisten_on unix:/tmp/kitty-ah.sock\n";
        let _guard = setup_test_home_with_config(test_config);

        let kitty = KittyMultiplexer::default();
        let result = kitty.read_default_config();

        // Verify the config was read correctly
        match result {
            Ok(config) => {
                assert!(!config.is_empty(), "Config file should not be empty");
                assert_eq!(
                    config, test_config,
                    "Config content should match what was written"
                );
                tracing::debug!(bytes = config.len(), "successfully read kitty config");
            }
            Err(e) => {
                panic!("Failed to read config file: {:?}", e);
            }
        }
    }

    /// Verifies appropriate error when config file is missing.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_read_default_config_missing_file() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = setup_test_home_without_config();

        let kitty = KittyMultiplexer::default();
        let result = kitty.read_default_config();

        // Verify we get an appropriate error
        match result {
            Ok(_) => {
                panic!("Should have failed when config file doesn't exist");
            }
            Err(MuxError::CommandFailed(msg)) => {
                assert!(
                    msg.contains("kitty.conf"),
                    "Error message should mention kitty.conf: {}",
                    msg
                );
                tracing::debug!(error = msg, "expected error for missing config");
            }
            Err(e) => {
                panic!("Unexpected error type: {:?}", e);
            }
        }
    }

    /// Verifies detection of allow_remote_control setting in config.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_check_remote_control_from_config() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test case 1: Config with remote control enabled
        {
            let test_config = "# Kitty configuration\nallow_remote_control yes\nlisten_on unix:/tmp/kitty-ah.sock\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();
            let result = kitty.check_remote_control_from_config();

            assert!(result.is_ok(), "Should successfully read config");
            assert!(
                result.unwrap(),
                "Should detect 'allow_remote_control yes' in config"
            );
            tracing::debug!("remote control enabled detected");
        }

        // Test case 2: Config without remote control enabled (commented out)
        {
            let test_config = "# Kitty configuration\n# allow_remote_control yes\nlisten_on unix:/tmp/kitty-ah.sock\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();
            let result = kitty.check_remote_control_from_config();

            assert!(result.is_ok(), "Should successfully read config");
            assert!(
                !result.unwrap(),
                "Should not detect remote control when commented out"
            );
            tracing::debug!("remote control disabled detected");
        }

        // Test case 3: Config with 'allow_remote_control no'
        {
            let test_config = "# Kitty configuration\nallow_remote_control no\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();
            let result = kitty.check_remote_control_from_config();

            assert!(result.is_ok(), "Should successfully read config");
            assert!(
                !result.unwrap(),
                "Should not detect remote control when set to 'no'"
            );
            tracing::debug!("'allow_remote_control no' handled correctly");
        }
    }

    /// Verifies detection of enabled_layouts splits setting in config.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_check_enable_layout_split_from_config() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test case 1: Config with layout split enabled
        {
            let test_config =
                "# Kitty configuration\nenabled_layouts splits\nallow_remote_control yes\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();
            let result = kitty.check_enable_layout_split_from_config();

            assert!(result.is_ok(), "Should successfully read config");
            assert!(
                result.unwrap(),
                "Should detect 'enabled_layouts splits' in config"
            );
            tracing::debug!("layout split enabled detected");
        }

        // Test case 2: Config without layout split setting
        {
            let test_config = "# Kitty configuration\nallow_remote_control yes\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();
            let result = kitty.check_enable_layout_split_from_config();

            assert!(result.is_ok(), "Should successfully read config");
            assert!(
                !result.unwrap(),
                "Should not detect layout split when not present"
            );
            tracing::debug!("missing layout split setting handled");
        }

        // Test case 3: Config with layout split commented out
        {
            let test_config =
                "# Kitty configuration\n# enabled_layouts splits\nallow_remote_control yes\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();
            let result = kitty.check_enable_layout_split_from_config();

            assert!(result.is_ok(), "Should successfully read config");
            assert!(
                !result.unwrap(),
                "Should not detect layout split when commented out"
            );
            tracing::debug!("commented layout split handled");
        }

        // Test case 4: Both settings enabled
        {
            let test_config = "# Kitty configuration\nallow_remote_control yes\nenabled_layouts splits\nlisten_on unix:/tmp/kitty-ah.sock\n";
            let _guard = setup_test_home_with_config(test_config);

            let kitty = KittyMultiplexer::default();

            let remote_result = kitty.check_remote_control_from_config();
            let layout_result = kitty.check_enable_layout_split_from_config();

            assert!(
                remote_result.is_ok() && layout_result.is_ok(),
                "Should successfully read config"
            );
            assert!(
                remote_result.unwrap() && layout_result.unwrap(),
                "Should detect both settings when enabled"
            );
            tracing::debug!("both settings detected correctly");
        }
    }

    /// Verifies config methods return errors when config file is missing.
    #[test]
    #[serial_test::serial(env)]
    #[serial_test::file_serial]
    fn test_config_methods_with_missing_file() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = setup_test_home_without_config();

        let kitty = KittyMultiplexer::default();

        // Both methods should return an error when config file doesn't exist
        let remote_result = kitty.check_remote_control_from_config();
        let layout_result = kitty.check_enable_layout_split_from_config();

        // Verify both methods return errors
        assert!(
            remote_result.is_err(),
            "check_remote_control_from_config should fail when config file doesn't exist"
        );
        assert!(
            layout_result.is_err(),
            "check_enable_layout_split_from_config should fail when config file doesn't exist"
        );

        // Verify error messages are helpful
        match remote_result {
            Err(MuxError::CommandFailed(msg)) => {
                assert!(
                    msg.contains("kitty.conf"),
                    "Error should mention config file: {}",
                    msg
                );
                tracing::debug!(
                    error = msg,
                    "expected error for missing config (remote_control)"
                );
            }
            _ => panic!("Expected MuxError::CommandFailed"),
        }

        match layout_result {
            Err(MuxError::CommandFailed(msg)) => {
                assert!(
                    msg.contains("kitty.conf"),
                    "Error should mention config file: {}",
                    msg
                );
                tracing::debug!(
                    error = msg,
                    "expected error for missing config (layout_split)"
                );
            }
            _ => panic!("Expected MuxError::CommandFailed"),
        }
    }

    /// Verifies that version() returns a valid version string when kitty is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when kitty is available
        // This is a simple sanity check that the function works
        let mux = KittyMultiplexer::default();
        let version = mux.version();

        // If kitty is installed, we should get a version
        if std::process::Command::new("kitty").arg("--version").reliable_output().is_ok() {
            assert!(
                version.is_some(),
                "version() should return Some when kitty is available"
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

    /// GUI tests that require a running Kitty instance with a display server.
    ///
    /// These tests run under Xvfb automatically via `just test-rust`. On Linux,
    /// they hard-fail if DISPLAY is not set. On other platforms, they are skipped
    /// gracefully if a display server is unavailable.
    mod gui {
        use super::*;

        /// Verifies is_available() reports kitty availability based on config.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_kitty_availability() {
            let _env = crate::test_env::EnvSnapshot::take();
            {
                // When kitty is configured correctly is should be available
                let complete_config = "# Complete kitty configuration\nallow_remote_control yes\nlisten_on unix:/tmp/kitty-ah.sock\nenabled_layouts splits\n";
                let _guard = setup_test_home_with_config(complete_config);

                let kitty = KittyMultiplexer::default();
                let available = kitty.is_available();
                assert!(available);
            }

            {
                // When kitty is not configured it is NOT available
                let _guard = setup_test_home_without_config();

                let kitty = KittyMultiplexer::default();
                let available = kitty.is_available();
                assert!(!available);
            }
        }

        /// Verifies window creation with custom title and working directory.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_open_window_with_title_and_cwd() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            let opts = WindowOptions {
                title: Some("my-test-window-001"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window_id = kitty.open_window(&opts).unwrap();

            // Verify the window ID is numeric
            assert!(window_id.parse::<u32>().is_ok());

            // Verify the window actually exists in kitty
            assert!(
                kitty.window_exists(&window_id).unwrap_or(false),
                "Window {} should exist after creation",
                window_id
            );

            // Verify the window has the correct title
            let title = kitty.get_window_title(window_id).unwrap_or_default();
            assert_eq!(
                title, "my-test-window-001",
                "Window should have the correct title"
            );
            stop_test_kitty();
        }

        /// Verifies that a window can be opened with focus enabled.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_open_window_focus() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            let opts = WindowOptions {
                title: Some("focus-test-002"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: true, // Should focus the window
                init_command: None,
                env: None,
            };

            // This will open new tab and focus it
            let window_id = kitty.open_window(&opts).unwrap();
            // Verify the window was created
            assert!(kitty.window_exists(&window_id).unwrap_or(false));

            // Verify the window is now focused
            let focused_id = kitty.get_focused_tab_window_id().unwrap_or_default();
            assert_eq!(
                focused_id, window_id,
                "Window {} should be focused after creation with focus=true",
                window_id
            );

            let current_window = kitty.current_window().unwrap();
            assert_eq!(
                current_window,
                Some(window_id),
                "Window should be focused after creation with focus=true",
            );
            stop_test_kitty();
        }

        /// Verifies horizontal and vertical pane splitting functionality.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_split_pane() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            // Get initial window count
            let initial_windows = kitty.list_windows_detailed().unwrap_or_default();
            let initial_count = initial_windows.len();

            // Create a window to split from
            let window_opts = WindowOptions {
                title: Some("split-test-003"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window_id = kitty.open_window(&window_opts).unwrap();
            // Verify window was created
            assert!(kitty.window_exists(&window_id).unwrap_or(false));

            // Now try to split it horizontally
            let horizontal_split_pane_id = kitty
                .split_pane(
                    Some(&window_id),
                    Some(&window_id), // In kitty, panes are windows, so use window_id as pane_id
                    SplitDirection::Horizontal,
                    Some(60),
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Verify the new pane ID is numeric and different
            assert!(horizontal_split_pane_id.parse::<u32>().is_ok());
            assert_ne!(horizontal_split_pane_id, window_id);

            // Verify the new window actually exists
            assert!(
                kitty.window_exists(&horizontal_split_pane_id).unwrap_or(false),
                "New pane window {} should exist after split",
                horizontal_split_pane_id
            );

            // Now try to split it vertically
            let vertical_split_pane_id = kitty
                .split_pane(
                    Some(&window_id),
                    Some(&window_id),
                    SplitDirection::Vertical,
                    Some(70),
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Verify the new pane ID is numeric and different
            assert!(vertical_split_pane_id.parse::<u32>().is_ok());
            assert_ne!(vertical_split_pane_id, horizontal_split_pane_id);

            // Verify the new window actually exists
            assert!(
                kitty.window_exists(&vertical_split_pane_id).unwrap_or(false),
                "New pane window {} should exist after split",
                vertical_split_pane_id
            );

            // Verify we now have more windows
            let final_windows = kitty.list_windows_detailed().unwrap_or_default();
            assert!(
                final_windows.len() > initial_count,
                "Should have more than {} windows after split, got {}",
                initial_count,
                final_windows.len()
            );
            stop_test_kitty();
        }

        /// Verifies pane splitting with an initial command execution.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_split_pane_with_initial_command() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            let window_opts = WindowOptions {
                title: Some("split-cmd-test"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window_id = kitty.open_window(&window_opts).unwrap();
            // Split with initial command that should keep the pane alive
            let new_pane_id = kitty
                .split_pane(
                    Some(&window_id),
                    Some(&window_id),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    Some("sleep 1"), // Short sleep to test command execution
                )
                .unwrap();

            assert!(new_pane_id.parse::<u32>().is_ok());
            assert_ne!(new_pane_id, window_id);
            stop_test_kitty();
        }

        /// Verifies command execution and text sending to windows.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_run_command_and_send_text() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            let window_opts = WindowOptions {
                title: Some("cmd-text-test"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window_result = kitty.open_window(&window_opts);
            match window_result {
                Ok(window_id) => {
                    // Test run_command
                    let cmd_result = kitty.run_command(
                        &window_id,
                        "echo 'hello world'",
                        &CommandOptions::default(),
                    );
                    match cmd_result {
                        Ok(()) => {
                            // Command executed successfully
                            thread::sleep(Duration::from_millis(100));
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                        }
                        Err(e) => panic!("Unexpected error running command: {:?}", e),
                    }

                    // Test send_text
                    let text_result = kitty.send_text(&window_id, "some input text");
                    match text_result {
                        Ok(()) => {
                            // Text sent successfully
                            thread::sleep(Duration::from_millis(100));
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                        }
                        Err(e) => panic!("Unexpected error sending text: {:?}", e),
                    }

                    // Verify window still exists (if we can list windows)
                    let list_result = kitty.list_windows(Some("cmd-text-test"));
                    match list_result {
                        Ok(windows) => {
                            // Should find our test window
                            assert!(windows.iter().any(|w| w.parse::<u32>().is_ok()));
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                        }
                        Err(e) => panic!("Unexpected error listing windows: {:?}", e),
                    }
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Can't test commands if we can't create windows
                }
                Err(e) => panic!("Unexpected error creating window: {:?}", e),
            }
            stop_test_kitty();
        }

        /// Verifies window and pane focus switching operations.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_focus_window_and_pane() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            let window_opts1 = WindowOptions {
                title: Some("window1-005"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window_opts2 = WindowOptions {
                title: Some("window2-005"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window1_result = kitty.open_window(&window_opts1);
            let window2_result = kitty.open_window(&window_opts2);

            match (window1_result, window2_result) {
                (Ok(window1), Ok(window2)) => {
                    // Test window focusing - focus window1 first
                    let focus1_result = kitty.focus_window(&window1);
                    match focus1_result {
                        Ok(()) => {
                            // Verify window1 is now focused
                            let focused_id = kitty.current_window().unwrap_or_default();
                            assert_eq!(
                                focused_id,
                                Some(window1.clone()),
                                "Window {} should be focused after focus_window call",
                                window1
                            );
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                            return;
                        }
                        Err(e) => panic!("Unexpected error focusing window1: {:?}", e),
                    }

                    // Now focus window2
                    let focus2_result = kitty.focus_window(&window2);
                    match focus2_result {
                        Ok(()) => {
                            // Verify window2 is now focused
                            let focused_id = kitty.current_window().unwrap_or_default();
                            assert_eq!(
                                focused_id,
                                Some(window2.clone()),
                                "Window {} should be focused after focus_window call",
                                window2
                            );
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                        }
                        Err(e) => panic!("Unexpected error focusing window2: {:?}", e),
                    }

                    // Test pane focusing (same as window focusing in kitty) - focus back to window1
                    let pane_focus_result = kitty.focus_pane(&window1);
                    match pane_focus_result {
                        Ok(()) => {
                            // Verify window1 is focused again
                            let focused_id = kitty.current_window().unwrap_or_default();
                            assert_eq!(
                                focused_id,
                                Some(window1.clone()),
                                "Pane/window {} should be focused after focus_pane call",
                                window1
                            );
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                        }
                        Err(e) => panic!("Unexpected error focusing pane: {:?}", e),
                    }
                }
                _ => {
                    // Can't test focusing if we can't create windows
                }
            }
            stop_test_kitty();
        }

        /// Verifies window listing with optional title filtering.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_list_windows_filtering() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            // Create test windows
            let window_opts = vec![
                WindowOptions {
                    title: Some("alpha-window-006"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                    env: None,
                },
                WindowOptions {
                    title: Some("beta-window-006"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                    env: None,
                },
                WindowOptions {
                    title: Some("alpha-other-006"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                    env: None,
                },
            ];

            let mut created_windows = Vec::new();
            for opts in window_opts {
                match kitty.open_window(&opts) {
                    Ok(window_id) => {
                        created_windows.push(window_id);
                    }
                    Err(MuxError::CommandFailed(_)) => {
                        // Skip if remote control not available
                        return;
                    }
                    Err(e) => panic!("Unexpected error creating window: {:?}", e),
                }
            }

            // Give windows time to be created
            thread::sleep(Duration::from_millis(200));

            // List all windows
            let all_windows_result = kitty.list_windows(None);
            match all_windows_result {
                Ok(all_windows) => {
                    assert!(!all_windows.is_empty());
                    // All window IDs should be numeric
                    for window in &all_windows {
                        assert!(window.parse::<u32>().is_ok());
                    }
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when remote control fails
                    return;
                }
                Err(e) => panic!("Unexpected error listing all windows: {:?}", e),
            }

            // Filter by "alpha"
            let alpha_windows_result = kitty.list_windows(Some("alpha"));
            match alpha_windows_result {
                Ok(alpha_windows) => {
                    // Should find at least the alpha windows we created
                    assert!(!alpha_windows.is_empty());
                    for window in &alpha_windows {
                        assert!(window.parse::<u32>().is_ok());
                    }
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when remote control fails
                }
                Err(e) => panic!("Unexpected error listing alpha windows: {:?}", e),
            }

            // Filter by "beta"
            let beta_windows_result = kitty.list_windows(Some("beta"));
            match beta_windows_result {
                Ok(beta_windows) => {
                    assert!(!beta_windows.is_empty());
                    for window in &beta_windows {
                        assert!(window.parse::<u32>().is_ok());
                    }
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when remote control fails
                }
                Err(e) => panic!("Unexpected error listing beta windows: {:?}", e),
            }

            // Filter by non-existent title
            let none_windows_result = kitty.list_windows(Some("nonexistent"));
            match none_windows_result {
                Ok(none_windows) => {
                    // Should be empty or not contain our test windows
                    assert!(
                        none_windows.is_empty()
                            || !none_windows.iter().any(|w| created_windows.contains(w))
                    );
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when remote control fails
                }
                Err(e) => panic!("Unexpected error listing nonexistent windows: {:?}", e),
            }
            stop_test_kitty();
        }

        /// Verifies graceful error handling for operations on invalid windows.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_error_handling_invalid_window() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);
            // Try to focus a non-existent window
            let invalid_window = "99999".to_string();
            let result = kitty.focus_window(&invalid_window);
            // Should either succeed (if window exists) or fail gracefully
            match result {
                Ok(()) => {
                    // Window might exist
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when window doesn't exist or remote control fails
                }
                Err(e) => panic!("Unexpected error: {:?}", e),
            }
            stop_test_kitty();
        }

        /// Verifies graceful error handling for operations on invalid panes.
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_error_handling_invalid_pane() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            // Try to focus a non-existent pane
            let invalid_pane = "99999".to_string();
            let result = kitty.focus_pane(&invalid_pane);
            match result {
                Ok(()) => {
                    // Pane might exist
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when pane doesn't exist or remote control fails
                }
                Err(e) => panic!("Unexpected error: {:?}", e),
            }

            // Try to send text to non-existent pane
            let result = kitty.send_text(&invalid_pane, "test");
            match result {
                Ok(()) => {
                    // Pane might exist
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Expected when pane doesn't exist or remote control fails
                }
                Err(e) => panic!("Unexpected error: {:?}", e),
            }
            stop_test_kitty();
        }

        /// Verifies creation of a complex 3-pane layout (editor, agent, logs).
        #[test]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_complex_layout_creation() {
            let _env = crate::test_env::EnvSnapshot::take();
            skip_in_ci!("Kitty GUI tests require D-Bus services not available in CI");
            let Some(socket_path) = start_test_kitty_or_skip() else {
                return;
            };
            let _cleanup = KittyCleanupGuard;
            let kitty = KittyMultiplexer::with_socket_path(socket_path);

            // Get initial window count
            let initial_windows = kitty.list_windows_detailed().unwrap_or_default();
            let initial_count = initial_windows.len();

            // Create a main window
            let window_opts = WindowOptions {
                title: Some("complex-layout-008"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
                env: None,
            };

            let window_result = kitty.open_window(&window_opts);
            match window_result {
                Ok(window_id) => {
                    // Verify main window was created
                    assert!(kitty.window_exists(&window_id).unwrap_or(false));
                    assert_eq!(
                        kitty.get_window_title(window_id.clone()).unwrap_or_default(),
                        "complex-layout-008"
                    );

                    // Create a 3-"pane" layout: editor (left), agent (top-right), logs (bottom-right)
                    // In kitty terms, this means creating separate windows positioned relative to each other

                    // Create agent pane (top-right of main window)
                    let agent_result = kitty.split_pane(
                        Some(&window_id),
                        Some(&window_id),
                        SplitDirection::Horizontal,
                        Some(70), // 70% for editor (main window)
                        &CommandOptions::default(),
                        None,
                    );

                    match agent_result {
                        Ok(agent_pane) => {
                            // Verify agent pane was created
                            assert!(kitty.window_exists(&agent_pane).unwrap_or(false));
                            assert_ne!(agent_pane, window_id);

                            // Create logs pane (bottom-right, split from agent pane)
                            let logs_result = kitty.split_pane(
                                Some(&window_id),
                                Some(&agent_pane),
                                SplitDirection::Vertical,
                                Some(60), // 60% for agent, 40% for logs
                                &CommandOptions::default(),
                                None,
                            );

                            match logs_result {
                                Ok(logs_pane) => {
                                    // Verify logs pane was created
                                    assert!(kitty.window_exists(&logs_pane).unwrap_or(false));
                                    assert_ne!(logs_pane, window_id);
                                    assert_ne!(logs_pane, agent_pane);

                                    // Give panes time to be created and verify final state
                                    thread::sleep(Duration::from_millis(200));

                                    // Verify all "panes" (windows) exist
                                    let all_panes_result = kitty.list_panes(&window_id);
                                    match all_panes_result {
                                        Ok(all_panes) => {
                                            assert!(!all_panes.is_empty());
                                            // Should contain our main window and created panes
                                            assert!(all_panes.contains(&window_id));
                                            assert!(all_panes.contains(&agent_pane));
                                            assert!(all_panes.contains(&logs_pane));
                                        }
                                        Err(MuxError::CommandFailed(_)) => {
                                            // Expected when remote control fails
                                            return;
                                        }
                                        Err(e) => panic!("Unexpected error listing panes: {:?}", e),
                                    }

                                    // Verify we have the expected number of windows
                                    let final_windows =
                                        kitty.list_windows_detailed().unwrap_or_default();
                                    assert!(
                                        final_windows.len() >= initial_count + 2,
                                        "Should have at least {} windows after creating 2 splits, got {}",
                                        initial_count + 2,
                                        final_windows.len()
                                    );

                                    // Test focusing different panes and verify focus changes
                                    let _ = kitty.focus_window(&window_id);
                                    let focused = kitty.current_window().unwrap_or_default();
                                    assert_eq!(focused, Some(window_id));

                                    let _ = kitty.focus_pane(&agent_pane);
                                    let focused = kitty.current_window().unwrap_or_default();
                                    assert_eq!(focused, Some(agent_pane));

                                    let _ = kitty.focus_pane(&logs_pane);
                                    let focused = kitty.current_window().unwrap_or_default();
                                    assert_eq!(focused, Some(logs_pane));
                                }
                                Err(MuxError::CommandFailed(_)) => {
                                    // Expected when remote control fails
                                }
                                Err(e) => panic!("Unexpected error creating logs pane: {:?}", e),
                            }
                        }
                        Err(MuxError::CommandFailed(_)) => {
                            // Expected when remote control fails
                        }
                        Err(e) => panic!("Unexpected error creating agent pane: {:?}", e),
                    }
                }
                Err(MuxError::CommandFailed(_)) => {
                    // Can't test complex layout if we can't create windows
                }
                Err(e) => panic!("Unexpected error creating main window: {:?}", e),
            }
            stop_test_kitty();
        }
    }

    /// Regression test: a panicking test must not leak the spawned kitty
    /// remote-control socket file.
    ///
    /// `stop_test_kitty()` is the routine that owns teardown of the
    /// per-test kitty instance.  We construct a fake child + socket file,
    /// stash them into the global `TEST_KITTY` / `TEST_KITTY_SOCKET`
    /// slots, then invoke `stop_test_kitty()` from inside `catch_unwind`
    /// (after panicking) to assert it leaves the host clean.
    #[test]
    #[serial_test::serial(env)]
    #[cfg(unix)]
    fn test_stop_test_kitty_cleans_socket_after_panic() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = unique_test_log_path("stop-test-kitty-cleans-after-panic");
        std::fs::write(&log_path, "starting simulated panic cleanup regression\n")
            .expect("write kitty cleanup regression log");
        let socket_path = format!(
            "/tmp/kitty-ah-test-regression-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::fs::write(&socket_path, "").expect("write fake kitty socket");
        let child = std::process::Command::new("sleep")
            .arg("60")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let child_pid = child.id();

        *TEST_KITTY.lock().unwrap() = Some(child);
        *TEST_KITTY_SOCKET.lock().unwrap() = Some(socket_path.clone());

        let result = std::panic::catch_unwind(|| {
            // The panic propagates back to catch_unwind without skipping
            // teardown — we run it explicitly afterwards, which is exactly
            // what the harness's #[serial_test] guard does today.
            panic!("simulated test failure");
        });
        assert!(result.is_err());
        stop_test_kitty();

        for _ in 0..40 {
            unsafe {
                if libc::kill(child_pid as libc::pid_t, 0) != 0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        unsafe {
            assert_ne!(
                libc::kill(child_pid as libc::pid_t, 0),
                0,
                "stop_test_kitty must reap the child kitty process (pid={}); {}",
                child_pid,
                log_status(&log_path)
            );
        }

        assert!(
            !std::path::Path::new(&socket_path).exists(),
            "stop_test_kitty must remove the socket file at {}; {}",
            socket_path,
            log_status(&log_path)
        );
        std::fs::write(
            &log_path,
            format!(
                "child_pid={child_pid}\nsocket={socket_path}\nchild_reaped=true\nsocket_removed=true\n"
            ),
        )
        .expect("finalize kitty cleanup regression log");
    }

    /// A pane's environment values must never reach the log; their names may.
    ///
    /// `split_pane` handed the pane environment to kitty as `--env KEY=VALUE`
    /// arguments (a private launcher carries it now, see `crate::pane_env`).
    /// `run_kitty_command` recorded its whole argument list in its span
    /// (`args = ?args`, at INFO), which the log repeats on every event inside
    /// the span, and `split_pane` logged the list again at DEBUG. A stand-in
    /// `kitty` first on `PATH` answers the remote-control call and runs the
    /// new pane's program, so no kitty instance is needed or touched (see
    /// `crate::env_transport_tests::Sandbox`); a recorder as the pane's
    /// command shows the value still reaches the pane.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn pane_env_values_never_reach_the_log() {
        use crate::env_transport_tests::{PaneProgram, RunPanes, Sandbox};

        let _env = crate::test_env::EnvSnapshot::take();
        let mut sandbox = Sandbox::new("kitty-pane-env-values-never-reach-the-log");
        sandbox.stand_in(
            "kitty",
            "7",
            PaneProgram::ArgvAfterDoubleDash,
            RunPanes::Yes,
        );
        let recorder = sandbox.recorder("SECRET_TOKEN");
        let mux = KittyMultiplexer::with_socket_path(
            sandbox.bin.join("kitty.sock").to_string_lossy().into_owned(),
        );

        let env = [("SECRET_TOKEN", "xyz123")];
        let opts = CommandOptions {
            cwd: None,
            env: Some(&env),
        };
        let (split, logs) = crate::test_log_capture::capture_logs("kitty-pane-env-values", || {
            mux.split_pane(
                None,
                None,
                SplitDirection::Vertical,
                None,
                &opts,
                Some(&recorder.command()),
            )
        });
        let pane_log = sandbox.save_log();

        assert_eq!(
            split.as_deref().ok(),
            Some("7"),
            "split_pane should succeed against the stand-in: {split:?}; {}; {pane_log}",
            logs.location()
        );
        recorder.assert_received("xyz123", &pane_log);
        logs.assert_env_value_never_logged("SECRET_TOKEN", "xyz123");
    }
}

#[cfg(all(test, unix))]
#[path = "prompt_injection_tests/kitty.rs"]
mod prompt_injection_tests;
