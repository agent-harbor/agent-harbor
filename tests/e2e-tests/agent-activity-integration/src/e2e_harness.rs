// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Test Harness for Agent Activity TUI with real command tracing.
//!
//! This module provides an end-to-end test harness that:
//! - Uses the `CommandTraceBridge` to capture real trace events from the shim
//! - Runs test programs (P1-P8) under shim injection
//! - Feeds captured events to `AgentSessionViewModel`
//! - Supports screenshot capture at key points
//!
//! # Architecture
//!
//! ```text
//! +---------------+     +---------------------+     +------------------+
//! | Test Program  | --> | CommandTraceBridge  | --> | SessionEvent     |
//! | (P1-P8)       |     | (Unix socket)       |     | Channel          |
//! +---------------+     +---------------------+     +--------+---------+
//!                                                            |
//!                                                            v
//!                                                   +--------+---------+
//!                                                   | AgentSession     |
//!                                                   | ViewModel        |
//!                                                   +--------+---------+
//!                                                            |
//!                                                            v
//!                                                   +--------+---------+
//!                                                   | Screenshot       |
//!                                                   | Capture          |
//!                                                   +------------------+
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use agent_activity_integration::e2e_harness::E2ETestHarness;
//!
//! #[tokio::test]
//! async fn test_command_tracing() {
//!     let mut harness = E2ETestHarness::new("my_scenario").await.unwrap();
//!
//!     // Run a test program under the shim
//!     let result = harness.run_test_program("test-exit", &["--code", "0"]).await.unwrap();
//!     assert_eq!(result.exit_code, Some(0));
//!
//!     // Verify events were captured
//!     assert!(harness.events().iter().any(|e| matches!(e, SessionEvent::CommandStart { .. })));
//!
//!     // Capture a screenshot
//!     harness.assert_snapshot("after_command");
//! }
//! ```

use std::env;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

use ah_agents::command_trace_bridge::{CommandTraceBridge, CommandTraceBridgeConfig};
use ah_command_trace_e2e_tests::find_shim_path;
use ah_core::task_manager::SessionEvent;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use anyhow::{Context, Result, bail};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::screenshot::{
    STANDARD_RESOLUTIONS, capture_screenshot, normalize_content, snapshot_name,
};

/// Environment variable that overrides command timeout seconds for E2E runs.
const COMMAND_TIMEOUT_ENV: &str = "AH_E2E_COMMAND_TIMEOUT_SECS";

/// Default timeout for command execution.
///
/// This is intentionally generous because these tests run real subprocesses
/// and can execute under heavy contention during full-suite runs.
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Default time to wait for events after command completion (500ms).
const DEFAULT_EVENT_DRAIN_TIME: Duration = Duration::from_millis(500);

/// Result of running a command under the shim.
#[derive(Debug, Clone)]
pub struct CommandResult {
    /// The exit code of the command, if available.
    pub exit_code: Option<i32>,
    /// The raw stdout output.
    pub stdout: Vec<u8>,
    /// The raw stderr output.
    pub stderr: Vec<u8>,
    /// Whether the command was terminated by a signal.
    pub signal: Option<i32>,
    /// Whether the command timed out.
    pub timed_out: bool,
}

impl CommandResult {
    /// Returns true if the command completed successfully (exit code 0).
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }

    /// Returns stdout as a string (lossy UTF-8 conversion).
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    /// Returns stderr as a string (lossy UTF-8 conversion).
    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }
}

impl From<Output> for CommandResult {
    fn from(output: Output) -> Self {
        Self {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
            signal: None, // Would need platform-specific code to extract
            timed_out: false,
        }
    }
}

/// E2E test harness for Agent Activity TUI integration tests.
///
/// This harness integrates:
/// - Real command trace capture via `CommandTraceBridge`
/// - `AgentSessionViewModel` for processing events
/// - Screenshot capture at multiple resolutions
/// - Snapshot assertion with insta
pub struct E2ETestHarness {
    /// The command trace bridge that receives events from the shim.
    bridge: CommandTraceBridge,
    /// The view model that processes session events.
    vm: AgentSessionViewModel,
    /// Settings used for the view model.
    settings: Settings,
    /// Current theme for rendering.
    theme: Theme,
    /// Path to the shim library.
    shim_path: PathBuf,
    /// Temporary directory for the socket (kept alive).
    _temp_dir: TempDir,
    /// Collected session events.
    events: Vec<SessionEvent>,
    /// Event receiver from the bridge.
    event_rx: broadcast::Receiver<SessionEvent>,
    /// Scenario name for snapshot naming.
    scenario_name: String,
    /// Command timeout.
    timeout: Duration,
    /// Time to wait for events after command completion.
    event_drain_time: Duration,
    /// Viewport rows for the view model.
    viewport_rows: usize,
}

impl E2ETestHarness {
    /// Creates a new E2E test harness with real command tracing.
    ///
    /// This starts a `CommandTraceBridge` that listens on a Unix socket
    /// for trace events from the shim.
    ///
    /// # Arguments
    ///
    /// * `scenario_name` - Name used for snapshot naming and organization
    ///
    /// # Returns
    ///
    /// A new E2ETestHarness instance ready to run commands.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The shim library cannot be found
    /// - The temporary directory cannot be created
    /// - The command trace bridge cannot be started
    pub async fn new(scenario_name: &str) -> Result<Self> {
        // Find the shim library
        let shim_path = find_shim_path();
        if !shim_path.exists() {
            bail!(
                "Shim library not found at {:?}. Make sure to build with `cargo build -p ah-command-trace-shim`",
                shim_path
            );
        }
        info!(shim_path = %shim_path.display(), "Found shim library");

        // Create a temporary directory for the socket
        let temp_dir = TempDir::new().context("Failed to create temporary directory for socket")?;
        let socket_path = temp_dir.path().join("trace.sock");

        // Create broadcast channel for events
        let (event_tx, event_rx) = broadcast::channel(1024);

        // Start the command trace bridge
        let config = CommandTraceBridgeConfig {
            socket_path: socket_path.clone(),
        };
        let bridge = CommandTraceBridge::start(config, event_tx)
            .await
            .context("Failed to start command trace bridge")?;

        info!(
            socket_path = %socket_path.display(),
            "Command trace bridge started"
        );

        // Create the view model
        let settings = Self::test_settings();
        let theme = Theme::default();
        let viewport_rows = 10;
        let vm = AgentSessionViewModel::new(
            scenario_name.to_string(),
            Vec::new(),
            viewport_rows,
            settings.clone(),
            None,
            theme.clone(),
        );

        Ok(Self {
            bridge,
            vm,
            settings,
            theme,
            shim_path,
            _temp_dir: temp_dir,
            events: Vec::new(),
            event_rx,
            scenario_name: scenario_name.to_string(),
            timeout: command_timeout_from_env(),
            event_drain_time: DEFAULT_EVENT_DRAIN_TIME,
            viewport_rows,
        })
    }

    /// Returns default test settings.
    pub fn test_settings() -> Settings {
        Settings {
            active_sessions_activity_rows: Some(1000),
            ..Settings::default()
        }
    }

    /// Sets the command timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the event drain time (time to wait for events after command completion).
    pub fn with_event_drain_time(mut self, drain_time: Duration) -> Self {
        self.event_drain_time = drain_time;
        self
    }

    /// Sets the theme for rendering.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme.clone();
        self.vm = AgentSessionViewModel::new(
            self.scenario_name.clone(),
            Vec::new(),
            self.viewport_rows,
            self.settings.clone(),
            None,
            theme,
        );
        self
    }

    /// Sets the viewport rows for the view model.
    pub fn with_viewport_rows(mut self, rows: usize) -> Self {
        self.viewport_rows = rows;
        self.vm = AgentSessionViewModel::new(
            self.scenario_name.clone(),
            Vec::new(),
            rows,
            self.settings.clone(),
            None,
            self.theme.clone(),
        );
        self
    }

    /// Gets the socket path for this harness.
    pub fn socket_path(&self) -> &PathBuf {
        self.bridge.socket_path()
    }

    /// Gets the shim path for this harness.
    pub fn shim_path(&self) -> &PathBuf {
        &self.shim_path
    }

    /// Runs a command under the shim and captures trace events.
    ///
    /// This method:
    /// 1. Sets up environment variables for shim injection
    /// 2. Runs the command
    /// 3. Waits for events to be captured
    /// 4. Feeds events to the view model
    ///
    /// # Arguments
    ///
    /// * `program` - Path to the program to run
    /// * `args` - Arguments to pass to the program
    ///
    /// # Returns
    ///
    /// A `CommandResult` containing exit code, stdout, stderr, etc.
    ///
    /// # Errors
    ///
    /// Returns an error if the command cannot be started.
    pub async fn run_command(&mut self, program: &str, args: &[&str]) -> Result<CommandResult> {
        let socket_path = self.bridge.socket_path();
        let shim_path = &self.shim_path;

        debug!(
            program = program,
            args = ?args,
            socket_path = %socket_path.display(),
            "Running command under shim"
        );

        // On Windows, use Detours-based DLL injection
        #[cfg(target_os = "windows")]
        let result = {
            let output = tokio::time::timeout(
                self.timeout,
                ah_command_trace_e2e_tests::inject_shim_and_run(
                    shim_path,
                    &socket_path.to_string_lossy(),
                    program,
                    args,
                ),
            )
            .await
            .map_err(|_| anyhow::anyhow!("Command timed out after {:?}", self.timeout))?
            .map_err(|e| anyhow::anyhow!("Shim injection failed: {}", e))?;

            CommandResult::from(output)
        };

        // On Linux/macOS, use LD_PRELOAD/DYLD_INSERT_LIBRARIES env var injection
        #[cfg(not(target_os = "windows"))]
        let result = {
            let mut cmd = tokio::process::Command::new(program);
            cmd.kill_on_drop(true);
            cmd.args(args);

            #[cfg(target_os = "linux")]
            {
                cmd.env("LD_PRELOAD", shim_path.to_string_lossy().as_ref());
            }
            #[cfg(target_os = "macos")]
            {
                cmd.env(
                    "DYLD_INSERT_LIBRARIES",
                    shim_path.to_string_lossy().as_ref(),
                );
            }
            cmd.env("AH_CMDTRACE_SOCKET", socket_path.to_string_lossy().as_ref());
            cmd.env("AH_CMDTRACE_LOG", "1");

            let output = tokio::time::timeout(self.timeout, cmd.output())
                .await
                .map_err(|_| anyhow::anyhow!("Command timed out after {:?}", self.timeout))?
                .context("Failed to execute command")?;

            CommandResult::from(output)
        };

        // Wait for events to drain from the bridge
        tokio::time::sleep(self.event_drain_time).await;

        // Collect all pending events
        self.drain_events();

        if result.exit_code.is_none() && !result.timed_out {
            // Command was likely terminated by a signal
            warn!(
                program = program,
                "Command terminated without exit code (possibly by signal)"
            );
        }

        info!(
            program = program,
            exit_code = ?result.exit_code,
            events_captured = self.events.len(),
            "Command completed"
        );

        Ok(result)
    }

    /// Runs a test program (P1-P8) by name.
    ///
    /// Test programs are located in `target/debug` or `target/release`.
    ///
    /// # Arguments
    ///
    /// * `name` - Name of the test program (e.g., "test-exit", "test-output")
    /// * `args` - Arguments to pass to the program
    ///
    /// # Returns
    ///
    /// A `CommandResult` containing exit code, stdout, stderr, etc.
    pub async fn run_test_program(&mut self, name: &str, args: &[&str]) -> Result<CommandResult> {
        let program_path = find_test_program(name)?;
        self.run_command(program_path.to_str().unwrap(), args).await
    }

    /// Drains all pending events from the channel and feeds them to the view model.
    fn drain_events(&mut self) {
        loop {
            match self.event_rx.try_recv() {
                Ok(event) => {
                    debug!(event = ?std::mem::discriminant(&event), "Received event");
                    self.vm.handle_session_event(&event);
                    self.events.push(event);
                }
                Err(broadcast::error::TryRecvError::Empty) => {
                    break;
                }
                Err(broadcast::error::TryRecvError::Lagged(n)) => {
                    warn!(lagged = n, "Event receiver lagged, some events may be lost");
                    // Continue draining
                }
                Err(broadcast::error::TryRecvError::Closed) => {
                    warn!("Event channel closed");
                    break;
                }
            }
        }
    }

    /// Gets the captured events so far.
    pub fn events(&self) -> &[SessionEvent] {
        &self.events
    }

    /// Clears the captured events.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    /// Injects a synthetic event into the view model.
    ///
    /// This is useful for setting up initial state or testing specific scenarios.
    pub fn inject_event(&mut self, event: &SessionEvent) {
        self.vm.handle_session_event(event);
        self.events.push(event.clone());
    }

    /// Returns a mutable reference to the view model.
    pub fn vm(&mut self) -> &mut AgentSessionViewModel {
        &mut self.vm
    }

    /// Returns an immutable reference to the view model.
    pub fn vm_ref(&self) -> &AgentSessionViewModel {
        &self.vm
    }

    /// Renders the view model at a specific resolution.
    pub fn render_at_resolution(&self, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal =
            Terminal::new(TestBackend::new(width, height)).expect("Failed to create test terminal");

        terminal
            .draw(|f| {
                ah_tui::view::agent_session_view::render_agent_session(
                    f,
                    &self.vm,
                    &self.theme,
                    None,
                )
            })
            .expect("Failed to render");

        terminal.backend().buffer().clone()
    }

    /// Captures a screenshot at the current state and asserts against insta snapshots.
    ///
    /// This captures screenshots at all standard resolutions.
    pub fn assert_snapshot(&self, label: &str) {
        for &(width, height) in STANDARD_RESOLUTIONS {
            let buffer = self.render_at_resolution(width, height);
            let raw_content = capture_screenshot(&buffer);
            let normalized_content = normalize_content(&raw_content);
            let name = snapshot_name(label, (width, height));
            insta::assert_snapshot!(name, normalized_content);
        }
    }

    /// Captures a screenshot at a specific resolution only.
    pub fn assert_snapshot_at_resolution(&self, label: &str, resolution: (u16, u16)) {
        let buffer = self.render_at_resolution(resolution.0, resolution.1);
        let raw_content = capture_screenshot(&buffer);
        let normalized_content = normalize_content(&raw_content);
        let name = snapshot_name(label, resolution);
        insta::assert_snapshot!(name, normalized_content);
    }

    /// Returns the scenario name.
    pub fn scenario_name(&self) -> &str {
        &self.scenario_name
    }

    /// Shuts down the harness, cleaning up resources.
    pub async fn shutdown(self) {
        self.bridge.shutdown().await;
    }
}

fn command_timeout_from_env() -> Duration {
    env::var(COMMAND_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_COMMAND_TIMEOUT)
}

/// Finds a test program binary by name.
///
/// Test programs are located in `target/debug` or `target/release`,
/// depending on the build profile.
///
/// # Arguments
///
/// * `name` - Name of the test program (e.g., "test-exit", "test-output")
///
/// # Returns
///
/// The path to the test program binary.
///
/// # Errors
///
/// Returns an error if the test program cannot be found.
pub fn find_test_program(name: &str) -> Result<PathBuf> {
    // Prefer Cargo-provided binary paths for integration tests.
    // Cargo may expose either the literal bin name key or an underscore-normalized one.
    let env_keys = [
        format!("CARGO_BIN_EXE_{name}"),
        format!("CARGO_BIN_EXE_{}", name.replace('-', "_")),
    ];
    for key in env_keys {
        if let Ok(path) = env::var(&key) {
            let candidate = PathBuf::from(path);
            if candidate.exists() && candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    let mut candidate_dirs = vec![crate::test_programs_dir()];
    if let Ok(target_dir) = env::var("CARGO_TARGET_DIR") {
        let target_dir = PathBuf::from(target_dir);
        if let Ok(profile) = env::var("PROFILE") {
            candidate_dirs.push(target_dir.join(profile));
        }
        candidate_dirs.push(target_dir.join("debug"));
        candidate_dirs.push(target_dir.join("release"));
    }

    candidate_dirs.sort();
    candidate_dirs.dedup();

    for dir in &candidate_dirs {
        let exact_path = dir.join(name);
        if exact_path.exists() && exact_path.is_file() {
            return Ok(exact_path);
        }

        // On Windows, try with .exe extension.
        #[cfg(windows)]
        {
            let exe_path = dir.join(format!("{}.exe", name));
            if exe_path.exists() && exe_path.is_file() {
                return Ok(exe_path);
            }
        }
    }

    bail!(
        "Test program '{}' not found in search dirs {:?}. Make sure to build with `cargo build -p agent-activity-integration`",
        name,
        candidate_dirs
    )
}

/// Lists all available test programs.
///
/// # Returns
///
/// A vector of test program names that are available.
pub fn list_test_programs() -> Vec<String> {
    let programs_dir = crate::test_programs_dir();
    let known_programs = [
        "test-exit",
        "test-output",
        "test-interleaved",
        "test-binary",
        "test-long-running",
        "test-child-spawner",
        "test-signal-handler",
        "test-pipeline-filter",
    ];

    known_programs
        .iter()
        .filter(|name| {
            let path = programs_dir.join(name);
            path.exists() && path.is_file()
        })
        .map(|s| s.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    fn process_exists(pid: i32) -> bool {
        ["/bin/kill", "/usr/bin/kill"].iter().any(|kill| {
            std::process::Command::new(kill)
                .arg("-0")
                .arg(pid.to_string())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    }

    #[test]
    fn test_command_result_success() {
        let result = CommandResult {
            exit_code: Some(0),
            stdout: b"hello".to_vec(),
            stderr: Vec::new(),
            signal: None,
            timed_out: false,
        };
        assert!(result.success());
        assert_eq!(result.stdout_str(), "hello");
    }

    #[test]
    fn test_command_result_failure() {
        let result = CommandResult {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: b"error".to_vec(),
            signal: None,
            timed_out: false,
        };
        assert!(!result.success());
        assert_eq!(result.stderr_str(), "error");
    }

    #[test]
    fn test_command_result_timeout() {
        let result = CommandResult {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            signal: None,
            timed_out: true,
        };
        assert!(!result.success());
    }

    #[test]
    fn test_find_test_program_not_found() {
        let result = find_test_program("nonexistent-program");
        assert!(result.is_err());
    }

    #[test]
    fn test_list_test_programs() {
        // This test just verifies the function runs without panicking
        // The actual programs may or may not be built
        let _programs = list_test_programs();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timed_out_run_command_reaps_spawned_process() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("traced-command.pid");
        let script = tmp.path().join("slow-command.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' $$ > '{}'\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let mut harness = E2ETestHarness::new("timeout_reaps_spawned_process")
            .await
            .unwrap()
            .with_timeout(Duration::from_secs(1));
        let result = harness.run_command(script.to_str().unwrap(), &[]).await;
        harness.shutdown().await;
        assert!(
            result.as_ref().is_err_and(|err| err.to_string().contains("Command timed out")),
            "expected run_command timeout, got {result:?}"
        );

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("slow command should write pid before timeout")
            .trim()
            .parse()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while process_exists(pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !process_exists(pid),
            "timed out waiting for traced child process {pid} to be reaped"
        );
    }
}
