// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LocalTaskManager Harness Implementation (M2)
//!
//! This module implements the TestHarness trait for LocalTaskManager, enabling
//! unified scenario testing through the task manager's event recording system.
//!
//! # Architecture
//!
//! The LocalTaskHarness uses:
//! - **LocalTaskManager**: Direct task execution with multiplexer integration
//! - **Task Events**: Event stream via Unix domain socket from the recorder
//! - **Mock Agent**: Uses mock-agent binary configured with scenario file
//! - **Event Collection**: Subscribes to task_events_receiver() for TestEvent conversion
//!
//! # Key Differences from ACP Client Harness
//!
//! Unlike the AcpClientHarness which communicates directly with agents via ACP:
//! - Events come from the recording system (via task_events_receiver())
//! - Agent is launched via TaskLaunchParams with acp_stdio_launch_command
//! - No direct stdin/stdout connection to agent
//! - Events are already aggregated by the LocalTaskManager
//!
//! # Event Flow
//!
//! ```text
//! mock-agent → LocalTaskManager → recording socket → task_events_receiver()
//!                                                    → TestEvent conversion
//! ```

use crate::mock_multiplexer::MockMultiplexer;
use crate::test_daemon::TestDaemonEnvironment;
use crate::test_harness::{TestEvent, TestHarness, TestState};
use crate::workspace_binaries;
use agent_client_protocol::StopReason;
use ah_core::local_task_manager::GenericLocalTaskManager;
use ah_core::task_manager::{
    StartingPoint, TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult,
};
use ah_core::{AgentExecutionConfig, WorkingCopyMode};
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentOutputConfig, AgentSoftware, AgentSoftwareBuild, TaskState,
};
use ah_mux_core::SplitMode;
use ah_process_output::ReliableOutput;
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

// Local-task matrix cases share a migration-heavy SQLite startup path. A fresh
// database can remain queued behind workspace-wide process and I/O contention
// for longer than the database crate's generic 240-second floor. Keep the
// inner diagnostic timeout below nextest's 480-second spawn-heavy ceiling so
// the harness still has time to report the acquisition error and clean up.
const LOCAL_TASK_HARNESS_DB_CONNECT_TIMEOUT_SECS: u64 = 360;
#[cfg(test)]
const LOCAL_TASK_HARNESS_NEXTEST_TIMEOUT_SECS: u64 = 480;
#[cfg(test)]
const LOCAL_TASK_HARNESS_TIMEOUT_HEADROOM_SECS: u64 = 120;

fn local_task_harness_pool_config() -> ah_local_db::PoolConfig {
    ah_local_db::PoolConfig {
        connect_timeout: LOCAL_TASK_HARNESS_DB_CONNECT_TIMEOUT_SECS,
        ..ah_local_db::PoolConfig::default()
    }
}

fn is_git_repo(path: &Path) -> bool {
    Command::new("git")
        .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn ensure_minimal_git_repo(path: &Path) -> Result<()> {
    if is_git_repo(path) {
        return Ok(());
    }

    let init = Command::new("git")
        .args(["init"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to run git init")?;
    if !init.status.success() {
        anyhow::bail!("git init failed: {}", String::from_utf8_lossy(&init.stderr));
    }

    // Use local config so tests don't depend on user/global git config.
    Command::new("git")
        .args(["config", "user.email", "test@test.local"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to set git user.email")?;
    Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to set git user.name")?;

    // Avoid failures when user has global commit signing enabled.
    Command::new("git")
        .args(["config", "commit.gpgsign", "false"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to disable git commit signing")?;

    std::fs::write(path.join("README.md"), "# Test Repository\n")
        .context("Failed to write README.md")?;

    Command::new("git")
        .args(["add", "."])
        .current_dir(path)
        .reliable_output()
        .context("Failed to stage initial files")?;

    let commit = Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Initial commit",
        ])
        .current_dir(path)
        .reliable_output()
        .context("Failed to run git commit")?;
    if !commit.status.success() {
        anyhow::bail!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
    }

    let branch = Command::new("git")
        .args(["branch", "-M", "main"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to rename branch to main")?;
    if !branch.status.success() {
        anyhow::bail!(
            "git branch -M main failed: {}",
            String::from_utf8_lossy(&branch.stderr)
        );
    }

    Ok(())
}

/// LocalTaskManager harness implementation.
///
/// This harness tests the scenario execution through the LocalTaskManager
/// infrastructure, which normally would execute agents in terminal multiplexer
/// panes. For testing purposes, we use a mock multiplexer that doesn't require
/// actual terminal emulator software.
pub struct LocalTaskHarness {
    /// Loaded scenario
    /// Note: Currently unused but reserved for future scenario-based validation
    #[allow(dead_code)]
    scenario: Scenario,

    /// Path to the scenario file (needed to pass to mock-agent)
    scenario_path: PathBuf,

    /// Working directory for the test
    working_dir: PathBuf,

    /// How the session's working copy is materialized from `working_dir`.
    /// `InPlace` runs the agent in `working_dir` itself; `Worktree` has the
    /// task manager prepare an isolated Git worktree through `ah branch
    /// create`, which is the shape `ah task --working-copy worktree` launches.
    working_copy_mode: WorkingCopyMode,

    /// The `--fs-snapshots` provider the task manager prepares the working
    /// copy with (`None` leaves the provider to auto-detection).
    fs_snapshots: Option<String>,

    /// A scratch Agent Harbor cache root (`AH_CACHE_HOME`): where the Git
    /// provider puts session worktrees. Set for every isolated-workspace
    /// launch so the test never writes the host's real cache, and so the
    /// test can look at what the session left behind.
    cache_root: Option<PathBuf>,

    /// Where the launched session actually runs (the first entry of the
    /// launch result's `working_dirs`): `working_dir` for an in-place launch,
    /// the prepared worktree otherwise.
    session_working_dir: Option<PathBuf>,

    /// Timeout for operations
    timeout: Duration,

    /// Idle timeout after the last observed event
    idle_timeout: Duration,

    /// LocalTaskManager instance (created when needed)
    task_manager: Option<std::sync::Arc<GenericLocalTaskManager>>,

    /// MockMultiplexer kept alive for the harness lifetime so its `Drop`
    /// impl doesn't kill the spawned agent process between launch and the
    /// first event-collection pass. The launcher holds a clone of this
    /// multiplexer inside its `SessionLauncher`; without keeping a copy
    /// here, the only strong reference would be dropped at the end of
    /// `ensure_task_launched`, which would `kill_all_processes`.
    multiplexer: Option<MockMultiplexer>,

    /// Persistent broadcast receiver subscribed once at launch so the
    /// initial `Status::Running` event isn't lost between launch and
    /// the first `collect_events` call. Subsequent `send_prompt` calls
    /// continue to drain from this same receiver to preserve event
    /// ordering across multi-turn conversations.
    event_rx: Option<broadcast::Receiver<ah_core::task_manager::SessionEvent>>,

    /// Session ID from launched task
    session_id: Option<String>,

    /// Optional externally assigned session identity. Cross-surface E2E tests
    /// use the REST session id so HTTP moderation and the production local
    /// launcher registry address the same ACP consumer.
    requested_session_id: Option<String>,

    /// The model the launch names for the agent (`AgentChoice::model`;
    /// `--model` on the `ah acp client` command). `None` names no model, so
    /// the client keeps the agent's native selection instead of sending
    /// `session/set_model`, which `mock-agent` does not implement: a launch
    /// that names a model fails at session start until
    /// `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`
    /// is resolved. Tests whose subject is the session's lifecycle rather
    /// than model selection leave it unnamed.
    agent_model: Option<String>,

    /// Accumulated events from all prompts
    all_events: Vec<TestEvent>,

    /// Last stop reason observed
    last_stop_reason: Option<StopReason>,

    /// Saved value of `_AH_TEST_HOME` before the harness overrode it.
    /// Restored in [`cleanup()`] so parallel-safe `#[serial]` tests don't
    /// leak env-var side effects.
    original_test_home: Option<Option<OsString>>,

    /// Saved value of `AH_HOME` before the harness overrode it.
    original_ah_home: Option<Option<OsString>>,

    /// Saved value of `AH_CACHE_HOME` before the harness pointed it at
    /// `cache_root`.
    original_ah_cache_home: Option<Option<OsString>>,

    /// Saved value of `AH_BIN` before the harness pointed core launches at the
    /// workspace-built `ah` binary.
    original_ah_bin: Option<Option<OsString>>,

    /// Saved value of `AH_TASK_MANAGER_DIRECT_SOCKET` before the harness
    /// forced the launcher into direct-socket forwarding mode.
    original_ah_direct_socket: Option<Option<OsString>>,

    /// Saved daemon-path variables. The harness replaces these with paths in
    /// its own workspace so an auto-daemonized recorder is never shared with
    /// another test and can be conclusively shut down.
    original_daemon_pid_file: Option<Option<OsString>>,
    original_daemon_control_socket: Option<Option<OsString>>,
    original_daemon_db_path: Option<Option<OsString>>,
    original_socket_dir: Option<Option<OsString>>,

    /// Identity boundary for the auto-daemonized process owned by this test.
    test_daemon: Option<TestDaemonEnvironment>,

    /// Recorder/launcher/agent process IDs terminated by the most recent
    /// explicit cleanup. Retaining them lets tests prove cleanup was
    /// non-vacuous without assuming an out-of-process daemon is required.
    terminated_owned_process_ids: Vec<u32>,

    /// Terminal status observed after explicit orderly cancellation. This is
    /// retained for teardown regressions; `Drop` cannot await the cancellation
    /// protocol and therefore does not populate it.
    cleanup_terminal_state: Option<TaskState>,
}

impl LocalTaskHarness {
    /// Create a new LocalTaskHarness from scenario and config.
    ///
    /// # Arguments
    ///
    /// * `scenario` - Loaded scenario to execute
    /// * `scenario_path` - Path to the scenario file (passed to mock-agent)
    /// * `working_dir` - Working directory for the test session
    /// * `timeout` - Timeout for operations
    ///
    /// # Returns
    ///
    /// A new LocalTaskHarness instance ready to execute scenarios.
    pub fn new(
        scenario: Scenario,
        scenario_path: PathBuf,
        working_dir: PathBuf,
        timeout: Duration,
        idle_timeout: Duration,
    ) -> Self {
        Self {
            scenario,
            scenario_path,
            working_dir,
            working_copy_mode: WorkingCopyMode::InPlace,
            fs_snapshots: None,
            cache_root: None,
            session_working_dir: None,
            timeout,
            idle_timeout,
            task_manager: None,
            multiplexer: None,
            event_rx: None,
            session_id: None,
            requested_session_id: None,
            agent_model: Some("test-model".to_string()),
            all_events: Vec::new(),
            last_stop_reason: None,
            original_test_home: None,
            original_ah_home: None,
            original_ah_cache_home: None,
            original_ah_bin: None,
            original_ah_direct_socket: None,
            original_daemon_pid_file: None,
            original_daemon_control_socket: None,
            original_daemon_db_path: None,
            original_socket_dir: None,
            test_daemon: None,
            terminated_owned_process_ids: Vec::new(),
            cleanup_terminal_state: None,
        }
    }

    /// Assign the session identity before launch.
    pub fn with_session_id(mut self, session_id: String) -> Self {
        self.requested_session_id = Some(session_id);
        self
    }

    /// Name `model` for the agent, or none (see the `agent_model` field).
    pub fn with_agent_model(mut self, model: Option<String>) -> Self {
        self.agent_model = model;
        self
    }

    /// Launch the session in an isolated working copy of `working_dir`
    /// prepared by the task manager (`mode`, with the `fs_snapshots`
    /// provider), putting the provider's state under `cache_root`.
    pub fn with_isolated_workspace(
        mut self,
        mode: WorkingCopyMode,
        fs_snapshots: Option<String>,
        cache_root: PathBuf,
    ) -> Self {
        self.working_copy_mode = mode;
        self.fs_snapshots = fs_snapshots;
        self.cache_root = Some(cache_root);
        self
    }

    /// Where the launched session runs: the prepared workspace for an
    /// isolated launch, `working_dir` for an in-place one. `None` before
    /// launch.
    pub fn session_working_dir(&self) -> Option<&Path> {
        self.session_working_dir.as_deref()
    }

    /// Launch the production local task/ACP stack without injecting an
    /// additional follow-up prompt.
    pub async fn launch(&mut self) -> Result<()> {
        self.ensure_task_launched().await
    }

    /// Handle used by cross-surface tests to route HTTP delivery into the same
    /// production structured-prompt registry.
    pub fn task_manager_handle(&self) -> Option<std::sync::Arc<GenericLocalTaskManager>> {
        self.task_manager.clone()
    }

    fn remember_env_slot(slot: &mut Option<Option<OsString>>, key: &str) {
        if slot.is_none() {
            *slot = Some(std::env::var_os(key));
        }
    }

    fn restore_env_slot(slot: &mut Option<Option<OsString>>, key: &str) {
        if let Some(value) = slot.take() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    /// Ensure the task manager is created and task is launched
    async fn ensure_task_launched(&mut self) -> Result<()> {
        if self.task_manager.is_some() && self.session_id.is_some() {
            // Already launched
            return Ok(());
        }

        // Track end-to-end launch timing so test logs show where stalls occur.
        let launch_start = Instant::now();
        info!("Creating LocalTaskManager with mock multiplexer");

        // Redirect home-based lookups to a writable temp directory.
        //
        // On NixOS CI runners the passwd home (`getpwuid_r`) may reside on a
        // read-only filesystem (EROFS). Two env vars must be overridden:
        //
        // * `_AH_TEST_HOME` — makes `resolve_real_user_home()` return a writable
        //   path instead of the passwd home. `launch_task()` uses it to set HOME
        //   in the spawned agent process.
        //
        // * `AH_HOME` — makes `Database::default_base_dir()` use a writable path
        //   for the SQLite database and recordings directory. Without this the
        //   `DatabaseManager::new()` call in the test process itself would fail.
        //
        // Both are restored in `cleanup()`.
        let fake_home = self.working_dir.join(".test-home");
        let ah_state = self.working_dir.join(".test-ah-state");
        std::fs::create_dir_all(&fake_home).context("create writable fake home for test")?;
        std::fs::create_dir_all(&ah_state).context("create writable AH_HOME for test")?;

        Self::remember_env_slot(&mut self.original_test_home, "_AH_TEST_HOME");
        Self::remember_env_slot(&mut self.original_ah_home, "AH_HOME");
        Self::remember_env_slot(
            &mut self.original_ah_direct_socket,
            "AH_TASK_MANAGER_DIRECT_SOCKET",
        );

        let daemon_dir = self.working_dir.join(".test-daemon");
        let daemon_socket_dir = daemon_dir.join("sockets");
        std::fs::create_dir_all(&daemon_socket_dir)
            .context("create isolated test daemon socket directory")?;
        let daemon_pid_file = daemon_dir.join("server.pid");
        let daemon_control_socket = daemon_dir.join("control.sock");
        let daemon_db_path = daemon_dir.join("daemon.sqlite");
        Self::remember_env_slot(&mut self.original_daemon_pid_file, "AH_DAEMON_PID_FILE");
        Self::remember_env_slot(
            &mut self.original_daemon_control_socket,
            "AH_DAEMON_CONTROL_SOCK",
        );
        Self::remember_env_slot(&mut self.original_daemon_db_path, "AH_DAEMON_DB_PATH");
        Self::remember_env_slot(&mut self.original_socket_dir, "AH_SOCKET_DIR");

        std::env::set_var("_AH_TEST_HOME", &fake_home);
        std::env::set_var("AH_HOME", &ah_state);
        if let Some(cache_root) = self.cache_root.as_ref() {
            // The Git snapshot provider resolves its worktree directory from
            // `AH_CACHE_HOME` first (`crates/ah-fs-snapshots/src/git.rs`), in
            // the `ah branch create` and `ah agent workspace cleanup` children
            // the task manager runs; both inherit this process's environment.
            std::fs::create_dir_all(cache_root).context("create scratch AH_CACHE_HOME")?;
            Self::remember_env_slot(&mut self.original_ah_cache_home, "AH_CACHE_HOME");
            std::env::set_var("AH_CACHE_HOME", cache_root);
        }
        // Force the launcher's task-event forwarder into direct-socket mode
        // so its structured `SessionEvent`s reach this harness's
        // `GenericLocalTaskManager` instead of being routed through a
        // (non-existent) daemon. See `spawn_task_event_forwarder` in
        // `ah-tui::acp_client` for the runtime branch.
        std::env::set_var("AH_TASK_MANAGER_DIRECT_SOCKET", "1");
        std::env::set_var("AH_DAEMON_PID_FILE", &daemon_pid_file);
        std::env::set_var("AH_DAEMON_CONTROL_SOCK", &daemon_control_socket);
        std::env::set_var("AH_DAEMON_DB_PATH", &daemon_db_path);
        std::env::set_var("AH_SOCKET_DIR", &daemon_socket_dir);

        info!(
            fake_home = %fake_home.display(),
            ah_state = %ah_state.display(),
            "Redirected _AH_TEST_HOME and AH_HOME to writable temp dirs"
        );

        let ah_bin =
            workspace_binaries::resolve_or_build_binary("ah").context("resolve ah binary")?;
        let mock_agent_bin = workspace_binaries::resolve_or_build_binary("mock-agent")
            .context("resolve mock-agent binary")?;

        Self::remember_env_slot(&mut self.original_ah_bin, "AH_BIN");
        std::env::set_var("AH_BIN", &ah_bin);
        self.test_daemon = Some(TestDaemonEnvironment::new(
            daemon_pid_file,
            daemon_control_socket,
            ah_bin.clone(),
        ));

        info!(
            ah_bin = %ah_bin.display(),
            mock_agent = %mock_agent_bin.display(),
            "Resolved workspace binaries for LocalTaskHarness"
        );

        // Create mock multiplexer (doesn't require actual terminal). We hold
        // onto a clone for the harness lifetime so that the spawned agent
        // process isn't killed when the `SessionLauncher`'s copy goes out
        // of scope at the end of this function.
        let multiplexer = MockMultiplexer::new();
        let multiplexer_for_launcher = multiplexer.clone();

        // Create agent execution config
        let config = AgentExecutionConfig {
            recording_disabled: false,
            config_file: None,
            mcp_config_path: None,
        };

        let db_url = format!("sqlite:{}", ah_state.join("agent-harbor.db").display());
        let pool_config = local_task_harness_pool_config();

        // Create LocalTaskManager so we can measure setup time separately from launch.
        let task_manager = std::sync::Arc::new(
            GenericLocalTaskManager::new_with_db_path_and_pool_config(
                config,
                None,
                &db_url,
                &pool_config,
            )
            .await
            .context("Failed to create LocalTaskManager")?,
        );
        info!(
            elapsed_ms = launch_start.elapsed().as_millis(),
            "LocalTaskManager created"
        );

        // M13c Pass D: build a `SessionLauncher` against the harness's
        // `MockMultiplexer` and route the launch through
        // `launch_via_task_manager`. The headless `LocalTaskManager` no
        // longer drives the multiplexer itself after Pass B.
        let session_launcher =
            ah_tui_multiplexer::SessionLauncher::new(multiplexer_for_launcher, None);

        // Build the agent launch command for mock-agent
        // The mock-agent binary reads scenarios and replays ACP responses.
        // The --scenario argument specifies which scenario file to use.
        // This enables the full M2 event flow:
        //   mock-agent → ah agent start --agent acp → AH_TASK_MANAGER_SOCKET → LocalTaskManager
        //
        // Construct AcpLaunchCommand directly instead of using from_command_string()
        // to avoid shell_words::split treating Windows backslashes as escape characters.
        let acp_launch_cmd = AcpLaunchCommand {
            binary: mock_agent_bin,
            args: vec![
                "--scenario".to_string(),
                self.scenario_path.to_string_lossy().to_string(),
            ],
        };

        info!("Mock agent command: {}", acp_launch_cmd.to_command_string());

        // Build AgentChoice with the ACP launch command
        let agent_choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "test".to_string(),
            },
            // An empty model is "unnamed": the launcher then emits no `--model`.
            model: self.agent_model.clone().unwrap_or_default(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Test Agent".to_string()),
            acp_stdio_launch_command: Some(acp_launch_cmd),
            tier: None,
        };

        // Build TaskLaunchParams
        let task_id = self
            .requested_session_id
            .clone()
            .unwrap_or_else(|| format!("test-{}", uuid::Uuid::new_v4()));

        // Use the builder pattern - note that models() is a private builder method
        // We need to use the public setters available through the builder
        let mut builder = TaskLaunchParams::builder();

        builder = builder
            .starting_point(StartingPoint::RepositoryBranch {
                repository: self.working_dir.to_string_lossy().to_string(),
                branch: "main".to_string(),
            })
            .working_copy_mode(self.working_copy_mode)
            .description("Test scenario execution".to_string())
            .agent_type(AgentSoftware::Acp)
            .split_mode(SplitMode::None)
            .focus(false)
            .record(true) // CRITICAL: Enable recording to get events
            .task_id(task_id.clone())
            .output_config(AgentOutputConfig::default())
            .headless(true); // CRITICAL: Enable headless mode for tests without TTY

        if let Some(fs_snapshots) = self.fs_snapshots.clone() {
            builder = builder.fs_snapshots(fs_snapshots);
        }

        // Add the agent choice using agents() method
        builder = builder.agents(vec![agent_choice]);

        let params = builder
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to build TaskLaunchParams: {}", e))?;

        info!("Launching task with ID: {}", task_id);

        // Launch the task and capture timing to highlight slow agent startup.
        let result = session_launcher.launch_via_task_manager(task_manager.as_ref(), params).await;

        match result {
            TaskLaunchResult::Success {
                session_ids,
                working_dirs,
            } => {
                if session_ids.is_empty() {
                    anyhow::bail!("Task launch succeeded but no session IDs returned");
                }

                let session_id = session_ids[0].clone();
                self.session_working_dir = working_dirs.first().cloned();
                info!("Task launched successfully with session ID: {}", session_id);

                // Subscribe to events BEFORE storing the task manager so the
                // first batch of events emitted by the launcher (notably the
                // initial `Status::Running` from `AcpAgentSession::start`)
                // are captured. Broadcast channels drop messages with no
                // subscribers, so subscribing after `collect_events` would
                // miss any events emitted between launch and the first call.
                let event_rx = task_manager.task_events_receiver(&session_id);

                self.session_id = Some(session_id);
                self.task_manager = Some(task_manager);
                self.multiplexer = Some(multiplexer);
                self.event_rx = Some(event_rx);

                info!(
                    total_elapsed_ms = launch_start.elapsed().as_millis(),
                    "Task launch complete"
                );

                Ok(())
            }
            TaskLaunchResult::Failure { error } => {
                anyhow::bail!("Task launch failed: {}", error)
            }
        }
    }

    /// Collect events from the task's event receiver
    async fn collect_events(&mut self) -> Result<Vec<TestEvent>> {
        let session_id = self.session_id.as_ref().context("Session ID not set")?.clone();

        info!("Collecting task events for session: {}", session_id);

        // Take ownership of the persistent receiver subscribed at launch time
        // so events emitted before the first `send_prompt` aren't lost
        // (broadcast channels drop messages with no subscribers). We re-store
        // it before returning so subsequent collect_events calls see a
        // continuous event stream across multi-turn conversations.
        let mut rx = self
            .event_rx
            .take()
            .context("Event receiver not initialized; did you call ensure_task_launched?")?;

        let mut events = Vec::new();
        let timeout_duration = self.timeout;
        let idle_timeout = self.idle_timeout;
        // Track elapsed time between events to spot long idle gaps in logs.
        let start = Instant::now();
        let mut last_event_at = start;
        let mut saw_event = false;

        info!("Collecting events with timeout: {:?}", timeout_duration);

        // Collect events until we hit a terminal state or timeout
        let overall_deadline = start + timeout_duration;

        loop {
            let now = Instant::now();
            let idle_deadline = if saw_event {
                last_event_at + idle_timeout
            } else {
                overall_deadline
            };
            let next_deadline = std::cmp::min(overall_deadline, idle_deadline);

            if now >= next_deadline {
                if now >= overall_deadline {
                    warn!(
                        total_elapsed_ms = start.elapsed().as_millis(),
                        "Overall timeout reached while collecting events"
                    );
                } else {
                    info!(
                        elapsed_since_last_ms = last_event_at.elapsed().as_millis(),
                        total_elapsed_ms = start.elapsed().as_millis(),
                        "Idle timeout reached after last event"
                    );
                }
                break;
            }

            let wait_duration = next_deadline.saturating_duration_since(now);
            let event_result = tokio::time::timeout(wait_duration, rx.recv()).await;

            match event_result {
                Ok(Ok(task_event)) => {
                    let now = Instant::now();
                    debug!(
                        elapsed_since_last_ms = now.duration_since(last_event_at).as_millis(),
                        total_elapsed_ms = now.duration_since(start).as_millis(),
                        "Received task event: {:?}",
                        task_event
                    );

                    // Convert SessionEvent to TestEvent
                    if let Some(test_event) = self.convert_session_event(task_event) {
                        if Self::event_resets_idle_timeout(&test_event) {
                            last_event_at = now;
                            saw_event = true;
                        }

                        events.push(test_event.clone());

                        // Check if this is a terminal status event
                        if let TestEvent::Status { state, .. } = &test_event {
                            if state.is_terminal() {
                                info!("Received terminal state: {:?}", state);
                                break;
                            }
                        }
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    // Include elapsed time to understand if lagging correlates with long waits.
                    warn!(
                        skipped,
                        elapsed_since_last_ms = last_event_at.elapsed().as_millis(),
                        total_elapsed_ms = start.elapsed().as_millis(),
                        "Event receiver lagged"
                    );
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    // The stream closed early, so log how long we waited overall.
                    info!(
                        total_elapsed_ms = start.elapsed().as_millis(),
                        "Event receiver closed"
                    );
                    break;
                }
                Err(_) => {
                    // Timeout hit our per-iteration deadline, so loop to evaluate idle/overall.
                    continue;
                }
            }
        }

        info!("Collected {} events", events.len());

        // Re-store the receiver so further collect_events calls continue
        // draining the same channel without losing intermediate events.
        self.event_rx = Some(rx);

        Ok(events)
    }

    /// Convert a SessionEvent to a TestEvent
    fn convert_session_event(
        &mut self,
        event: ah_core::task_manager::SessionEvent,
    ) -> Option<TestEvent> {
        use ah_core::task_manager::SessionEvent;

        match event {
            SessionEvent::Status { status, ts } => {
                let state = match status {
                    ah_domain_types::TaskState::Draft => TestState::Pending,
                    ah_domain_types::TaskState::Queued => TestState::Pending,
                    ah_domain_types::TaskState::Provisioning => TestState::Running,
                    ah_domain_types::TaskState::Running => TestState::Running,
                    ah_domain_types::TaskState::Pausing => TestState::Running,
                    ah_domain_types::TaskState::Paused => TestState::Running,
                    ah_domain_types::TaskState::Resuming => TestState::Running,
                    ah_domain_types::TaskState::Stopping => TestState::Running,
                    ah_domain_types::TaskState::Stopped => TestState::Cancelled,
                    ah_domain_types::TaskState::Completed => TestState::Completed,
                    ah_domain_types::TaskState::Failed => TestState::Failed,
                    ah_domain_types::TaskState::Cancelled => TestState::Cancelled,
                    ah_domain_types::TaskState::Merged => TestState::Completed,
                };

                Some(TestEvent::Status { state, ts })
            }

            SessionEvent::Log {
                level: _,
                message,
                tool_execution_id: _,
                ts,
            } => self.convert_log_message(message, ts),

            SessionEvent::Thought {
                thought,
                reasoning: _,
                ts,
            } => Some(TestEvent::Thinking {
                content: thought,
                ts,
            }),

            SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status: _,
                ts,
            } => Some(TestEvent::ToolUse {
                name: tool_name,
                args: tool_args,
                execution_id: tool_execution_id,
                ts,
            }),

            SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status: _,
                ts,
            } => Some(TestEvent::ToolResult {
                name: tool_name,
                output: tool_output,
                execution_id: tool_execution_id,
                ts,
            }),

            SessionEvent::FileEdit {
                file_path,
                lines_added: _,
                lines_removed: _,
                description,
                ts,
            } => Some(TestEvent::FileEdit {
                path: file_path,
                description: description.unwrap_or_else(|| "File edit".to_string()),
                ts,
            }),

            SessionEvent::FileRead { file_path, ts } => Some(TestEvent::FileRead {
                path: file_path,
                ts,
            }),

            // Additional SessionEvent variants that we don't map to TestEvent
            SessionEvent::UserInput { .. } => None,
            SessionEvent::SandboxCommandStarted { .. } => None,
            SessionEvent::SandboxCommandCompleted { .. } => None,
            SessionEvent::RawAcpMessage { .. } => None,
            SessionEvent::SubAgent { .. }
            | SessionEvent::Delegation { .. }
            | SessionEvent::Orchestration { .. }
            | SessionEvent::LlmRequest { .. }
            | SessionEvent::ContextFiles { .. } => None,

            // Workspace lifecycle events - convert to TestEvent::Workspace
            // The core SessionEvent has WorkspacePrepared which represents a "ready" state
            SessionEvent::WorkspacePrepared {
                working_dir,
                working_copy,
                provider,
                ts,
            } => Some(TestEvent::Workspace {
                status: "ready".to_string(),
                mount_path: Some(working_dir.to_string_lossy().to_string()),
                working_copy_mode: Some(working_copy),
                provider: Some(provider),
                error: None,
                ts,
            }),
            // Fine-grained command trace events
            SessionEvent::CommandStart { .. } => None,
            SessionEvent::CommandChunk { .. } => None,
            SessionEvent::CommandEnd { .. } => None,
            SessionEvent::FileWrite { .. } => None,
            // Agent messages from PTY stream processing
            SessionEvent::AgentMessage {
                content,
                is_thinking,
                ts,
                ..
            } => {
                // Map AgentMessage to Thinking events in test harness
                if is_thinking {
                    Some(TestEvent::Thinking { content, ts })
                } else {
                    Some(TestEvent::Text { content, ts })
                }
            }
            // Plan and turn complete events
            SessionEvent::Plan { .. } => None,
            SessionEvent::TurnComplete { .. } => None,
            // Blocking-question timeline event (Agent-Question-Automation M7):
            // not surfaced as a TestEvent (the harness asserts on the scenario
            // TimelineEvent stream, not this bridged event).
            SessionEvent::AgentQuestion { .. } => None,
            // Account-affinity lifecycle events carry no scenario-visible output.
            SessionEvent::SessionAccount { .. } => None,
            // A user-set priority change is not agent activity.
            SessionEvent::PriorityChanged { .. } => None,
            // A usage record (LRC-AREQ1) is not a scenario event.
            SessionEvent::LlmUsage { .. }
            | SessionEvent::AgentSessionReport { .. }
            | SessionEvent::CostLineage { .. }
            // The published prevented-halts level (PHM-AREQ1) is derived
            // state a surface displays, not a scenario event.
            | SessionEvent::PreventedHalts { .. } => None,
        }
    }

    fn convert_log_message(
        &mut self,
        message: String,
        ts: chrono::DateTime<chrono::Utc>,
    ) -> Option<TestEvent> {
        let trimmed = message.trim_start();

        // `ah acp client` emits serialized `SessionEvent` JSON to stdout when
        // it runs headlessly. The recorder sees those lines as PTY log lines,
        // while the direct event socket may deliver the same event slightly
        // later under full-suite load. Preserve the structured event semantics
        // instead of treating the JSON as user-visible assistant text.
        if trimmed.starts_with('{') {
            if let Ok(event) = serde_json::from_str::<ah_core::task_manager::SessionEvent>(trimmed)
            {
                return self.convert_session_event(event);
            }
        }

        if Self::is_runtime_diagnostic_log(trimmed) {
            return None;
        }

        Some(TestEvent::Text {
            content: message,
            ts,
        })
    }

    fn is_runtime_diagnostic_log(message: &str) -> bool {
        message.starts_with("[stackable-hooks]")
            || message.contains("ah_command_trace_shim::")
            || message.contains("[ah-command-trace-shim]")
    }

    fn event_resets_idle_timeout(event: &TestEvent) -> bool {
        !matches!(
            event,
            TestEvent::Status { state, .. } if !state.is_terminal()
        )
    }

    /// Return recorder/launcher/agent process IDs terminated by the latest
    /// explicit cleanup.
    pub fn terminated_owned_process_ids(&self) -> &[u32] {
        &self.terminated_owned_process_ids
    }

    /// Terminal state observed by the latest explicit [`Self::cleanup`].
    pub fn cleanup_terminal_state(&self) -> Option<TaskState> {
        self.cleanup_terminal_state
    }

    async fn request_orderly_shutdown(&mut self) -> Result<()> {
        let (Some(task_manager), Some(session_id)) =
            (self.task_manager.clone(), self.session_id.clone())
        else {
            return Ok(());
        };
        let mut status = task_manager.task_status_watcher(&session_id).ok_or_else(|| {
            anyhow::anyhow!(
                "launched session {session_id} has no status watcher during explicit cleanup"
            )
        })?;
        let observed = *status.borrow();
        if matches!(
            observed,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        ) {
            self.cleanup_terminal_state = Some(observed);
            if observed == TaskState::Failed {
                anyhow::bail!("session {session_id} failed before explicit cleanup");
            }
            return Ok(());
        }

        match task_manager.clear_task(&session_id).await {
            TaskStopResult::Success => {}
            TaskStopResult::Failure { error } => {
                let current = *status.borrow_and_update();
                self.cleanup_terminal_state = matches!(
                    current,
                    TaskState::Completed
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Merged
                )
                .then_some(current);
                if current == TaskState::Failed {
                    anyhow::bail!(
                        "session {session_id} failed while explicit cleanup could not signal it: {error}"
                    );
                }
                if self.cleanup_terminal_state.is_some() {
                    return Ok(());
                }
                anyhow::bail!(
                    "failed to request orderly cleanup for session {session_id}: {error}"
                );
            }
        }

        let terminal = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let current = *status.borrow_and_update();
                if matches!(
                    current,
                    TaskState::Completed
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Merged
                ) {
                    return Ok::<TaskState, anyhow::Error>(current);
                }
                status.changed().await.map_err(|_| {
                    anyhow::anyhow!(
                        "status channel for session {session_id} closed before terminal cleanup"
                    )
                })?;
            }
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!("session {session_id} did not terminate within the cleanup deadline")
        })??;
        self.cleanup_terminal_state = Some(terminal);
        if terminal == TaskState::Failed {
            anyhow::bail!("session {session_id} reported a genuine failure during cleanup");
        }
        Ok(())
    }

    fn restore_environment(&mut self) {
        Self::restore_env_slot(&mut self.original_test_home, "_AH_TEST_HOME");
        Self::restore_env_slot(&mut self.original_ah_home, "AH_HOME");
        Self::restore_env_slot(&mut self.original_ah_cache_home, "AH_CACHE_HOME");
        Self::restore_env_slot(&mut self.original_ah_bin, "AH_BIN");
        Self::restore_env_slot(
            &mut self.original_ah_direct_socket,
            "AH_TASK_MANAGER_DIRECT_SOCKET",
        );
        Self::restore_env_slot(&mut self.original_daemon_pid_file, "AH_DAEMON_PID_FILE");
        Self::restore_env_slot(
            &mut self.original_daemon_control_socket,
            "AH_DAEMON_CONTROL_SOCK",
        );
        Self::restore_env_slot(&mut self.original_daemon_db_path, "AH_DAEMON_DB_PATH");
        Self::restore_env_slot(&mut self.original_socket_dir, "AH_SOCKET_DIR");
    }

    fn teardown_owned_resources(&mut self) -> Result<Vec<u32>> {
        self.event_rx = None;
        self.task_manager = None;
        self.session_id = None;

        let process_result =
            self.multiplexer.as_ref().map(MockMultiplexer::kill_all_processes).transpose();
        self.multiplexer = None;

        let daemon_result =
            self.test_daemon.as_ref().map(TestDaemonEnvironment::terminate).transpose();
        self.test_daemon = None;
        self.restore_environment();
        match (process_result, daemon_result) {
            (Ok(processes), Ok(_)) => Ok(processes.unwrap_or_default()),
            (Err(process_error), Ok(_)) => Err(process_error),
            (Ok(_), Err(daemon_error)) => Err(daemon_error),
            (Err(process_error), Err(daemon_error)) => Err(anyhow::anyhow!(
                "owned process cleanup failed: {process_error:#}; incidental daemon cleanup failed: {daemon_error:#}"
            )),
        }
    }
}

impl Drop for LocalTaskHarness {
    fn drop(&mut self) {
        if let Err(error) = self.teardown_owned_resources() {
            warn!(%error, "failed to tear down LocalTaskHarness resources during drop");
        }
    }
}

#[async_trait(?Send)]
impl TestHarness for LocalTaskHarness {
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>> {
        info!("LocalTaskHarness: send_prompt({})", prompt);

        // Ensure task is launched.
        self.ensure_task_launched().await?;

        // Inject the prompt through the task manager so the launcher's
        // socket reader picks it up and dispatches via the ACP session's
        // `session/prompt`. We retry briefly because the recorder/launcher
        // may not have connected back to the task-manager socket yet at
        // the moment send_prompt is first called.
        let session_id = self.session_id.as_ref().context("Session ID not set")?.clone();
        let task_manager = self.task_manager.as_ref().context("Task manager not initialized")?;
        // The launcher/recorder needs to connect back to the task-manager
        // socket before the first prompt can be injected. That handshake is a
        // setup step, not part of the test's per-prompt event-collection
        // budget -- but the loop below was sharing the test's overall
        // `self.timeout`, so tests that set a tight value (e.g. 10s) flaked
        // under heavy parallel load when the handshake took longer than the
        // entire test was budgeted for. Use a generous floor for the inject
        // deadline so the connect wait is decoupled from event collection,
        // while preserving any longer overall timeout a test explicitly set.
        let inject_deadline = Instant::now() + self.timeout.max(Duration::from_secs(60));
        loop {
            match task_manager.send_prompt(&session_id, prompt.to_string()).await {
                Ok(()) => {
                    info!("Prompt forwarded to launcher via task manager socket");
                    break;
                }
                Err(e) => {
                    if Instant::now() >= inject_deadline {
                        anyhow::bail!(
                            "Failed to forward prompt to launcher within {:?}: {}",
                            self.timeout,
                            e
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }

        // Collect events from the task
        let events = self.collect_events().await?;

        // Store events
        self.all_events.extend(events.clone());

        // Extract stop reason from final status if present
        if let Some(TestEvent::Status { state, .. }) = events.last() {
            self.last_stop_reason = Some(match state {
                TestState::Completed => StopReason::EndTurn,
                TestState::Failed => StopReason::EndTurn, // No Error variant in StopReason
                TestState::Cancelled => StopReason::Cancelled,
                _ => StopReason::EndTurn,
            });
        }

        Ok(events)
    }

    fn last_stop_reason(&self) -> Option<StopReason> {
        self.last_stop_reason
    }

    async fn cleanup(&mut self) -> Result<()> {
        info!("LocalTaskHarness: cleanup");
        self.cleanup_terminal_state = None;
        let shutdown_result = self.request_orderly_shutdown().await;
        let teardown_result = self.teardown_owned_resources();
        match (shutdown_result, teardown_result) {
            (Ok(()), Ok(processes)) => {
                self.terminated_owned_process_ids = processes;
                Ok(())
            }
            (Err(shutdown_error), Ok(processes)) => {
                self.terminated_owned_process_ids = processes;
                Err(shutdown_error)
            }
            (Ok(()), Err(teardown_error)) => Err(teardown_error),
            (Err(shutdown_error), Err(teardown_error)) => Err(anyhow::anyhow!(
                "orderly shutdown failed: {shutdown_error:#}; resource teardown failed: {teardown_error:#}"
            )),
        }
    }
}

/// Builder for LocalTaskHarness
pub struct LocalTaskHarnessBuilder {
    scenario_path: PathBuf,
    working_dir: Option<PathBuf>,
    timeout: Duration,
    idle_timeout: Duration,
    session_id: Option<String>,
    isolated_workspace: Option<(WorkingCopyMode, Option<String>, PathBuf)>,
    /// `Some(model)` overrides the harness's default agent model; see
    /// [`LocalTaskHarness::with_agent_model`].
    agent_model: Option<Option<String>>,
}

impl LocalTaskHarnessBuilder {
    /// Create a new builder with the scenario path
    pub fn new(scenario_path: PathBuf) -> Self {
        Self {
            scenario_path,
            working_dir: None,
            timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(2),
            session_id: None,
            isolated_workspace: None,
            agent_model: None,
        }
    }

    /// Name `model` for the agent, or none; see
    /// [`LocalTaskHarness::with_agent_model`].
    pub fn agent_model(mut self, model: Option<String>) -> Self {
        self.agent_model = Some(model);
        self
    }

    /// Run the session in an isolated working copy the task manager prepares
    /// (`mode`, `fs_snapshots` provider) with the provider's state under
    /// `cache_root`; see [`LocalTaskHarness::with_isolated_workspace`].
    pub fn isolated_workspace(
        mut self,
        mode: WorkingCopyMode,
        fs_snapshots: Option<String>,
        cache_root: PathBuf,
    ) -> Self {
        self.isolated_workspace = Some((mode, fs_snapshots, cache_root));
        self
    }

    /// Set the working directory
    pub fn working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Set the timeout
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the idle timeout after the last observed event
    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// Reuse an externally created session id for cross-surface E2E coverage.
    pub fn session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Build the harness
    pub async fn build(self) -> Result<LocalTaskHarness> {
        // Load scenario
        let scenario =
            Scenario::from_file(&self.scenario_path).context("Failed to load scenario")?;

        // Determine working directory
        let working_dir = self
            .working_dir
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        ensure_minimal_git_repo(&working_dir).with_context(|| {
            format!(
                "Failed to initialize minimal git repository in working_dir={}",
                working_dir.display()
            )
        })?;

        let harness = LocalTaskHarness::new(
            scenario,
            self.scenario_path,
            working_dir,
            self.timeout,
            self.idle_timeout,
        );
        let harness = match self.isolated_workspace {
            Some((mode, fs_snapshots, cache_root)) => {
                harness.with_isolated_workspace(mode, fs_snapshots, cache_root)
            }
            None => harness,
        };
        let harness = match self.agent_model {
            Some(model) => harness.with_agent_model(model),
            None => harness,
        };
        Ok(match self.session_id {
            Some(session_id) => harness.with_session_id(session_id),
            None => harness,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_mux_core::Multiplexer;
    use std::ffi::OsString;
    use tempfile::TempDir;

    struct EnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set_path(key: &'static str, path: &Path) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, path);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn scenarios_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests")
            .join("scenarios")
    }

    /// Tests LocalTaskHarness builder sets timeout and working directory.
    #[tokio::test]
    async fn test_local_task_harness_creation() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(10))
            .idle_timeout(Duration::from_secs(2))
            .build()
            .await?;

        assert_eq!(harness.timeout, Duration::from_secs(10));
        assert!(harness.working_dir.exists());
        // Verify scenario_path is stored for mock-agent command generation
        assert_eq!(harness.scenario_path, scenario_path);

        Ok(())
    }

    /// Verifies MockMultiplexer works with GenericLocalTaskManager.
    #[tokio::test]
    async fn test_mock_multiplexer_integration() {
        let temp_dir = TempDir::new().expect("create isolated test home");
        let fake_home = temp_dir.path().join("home");
        let ah_home = temp_dir.path().join("ah-home");
        std::fs::create_dir_all(&fake_home).expect("create fake user home");
        std::fs::create_dir_all(&ah_home).expect("create isolated AH_HOME");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", &fake_home);
        let _ah_home = EnvVarGuard::set_path("AH_HOME", &ah_home);

        let mux = MockMultiplexer::new();

        assert!(mux.is_available());
        assert_eq!(mux.id(), "mock");

        // Should be able to create a task manager with it
        let config = AgentExecutionConfig {
            recording_disabled: false,
            config_file: None,
            mcp_config_path: None,
        };
        let _ = mux;
        let db_url = format!("sqlite:{}", ah_home.join("agent-harbor.db").display());
        let pool_config = local_task_harness_pool_config();
        let result = GenericLocalTaskManager::new_with_db_path_and_pool_config(
            config,
            None,
            &db_url,
            &pool_config,
        )
        .await;

        if let Err(err) = result {
            panic!("Should create LocalTaskManager: {err:?}");
        }
    }

    #[test]
    fn local_task_harness_retains_sqlite_connect_timeout_headroom() {
        let pool_config = local_task_harness_pool_config();
        assert_eq!(
            pool_config.connect_timeout,
            LOCAL_TASK_HARNESS_DB_CONNECT_TIMEOUT_SECS
        );
        assert_eq!(
            pool_config.connect_timeout + LOCAL_TASK_HARNESS_TIMEOUT_HEADROOM_SECS,
            LOCAL_TASK_HARNESS_NEXTEST_TIMEOUT_SECS,
            "the database timeout must leave nextest time for diagnostics and cleanup"
        );
    }
}
