// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock multiplexer for testing LocalTaskManager
//!
//! This module provides a minimal multiplexer implementation that spawns real
//! processes but doesn't create terminal windows or panes. This allows testing
//! the LocalTaskManager event flow without requiring a real terminal multiplexer.
//!
//! # Process Spawning
//!
//! When `split_pane` is called with an `initial_cmd`, this multiplexer:
//! 1. Records the command for test verification
//! 2. Actually spawns the process as a child (without terminal attachment)
//! 3. Tracks the spawned process for cleanup
//!
//! When `open_window` is called with `WindowOptions::init_command`, this multiplexer
//! also spawns that initial command as the "first pane" in the new window. This is
//! required for exercising code paths that use `init_command` (for example, to inject
//! environment variables at pane creation time in real multiplexers like tmux).
//!
//! This enables testing the full event flow:
//! ```text
//! LocalTaskManager → MockMultiplexer.split_pane(cmd) → spawn(cmd)
//!                                                      → process connects to socket
//!                                                      → events flow to LocalTaskManager
//! ```

use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{
    Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal as ProcessSignal,
    System,
};
use tracing::{debug, info, warn};
use wait_timeout::ChildExt;

const PROCESS_GRACE_PERIOD: Duration = Duration::from_secs(2);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug)]
struct ProcessIdentity {
    pid: u32,
    start_time: u64,
    depth: usize,
}

fn snapshot_process_tree(root_pid: u32) -> Vec<ProcessIdentity> {
    // Parent, start-time, and status data are part of sysinfo's minimal process
    // refresh. Avoid collecting CPU, memory, executable, and environment data
    // for every host process: a loaded development machine can have thousands
    // of entries, and cleanup must remain bounded independently of that count.
    let mut system = System::new();
    // Test harness: inspects the processes it started, statuses included (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::new());
    let root = SysPid::from_u32(root_pid);
    let Some(root_process) = system.process(root) else {
        return Vec::new();
    };
    let mut depths = HashMap::from([(root, 0usize)]);
    loop {
        let mut added = false;
        for (pid, process) in system.processes() {
            if process.thread_kind().is_some() || depths.contains_key(pid) {
                continue;
            }
            let Some(parent_depth) = process.parent().and_then(|parent| depths.get(&parent)) else {
                continue;
            };
            depths.insert(*pid, parent_depth + 1);
            added = true;
        }
        if !added {
            break;
        }
    }
    let mut identities = depths
        .into_iter()
        .filter_map(|(pid, depth)| {
            system.process(pid).map(|process| ProcessIdentity {
                pid: pid.as_u32(),
                start_time: process.start_time(),
                depth,
            })
        })
        .collect::<Vec<_>>();
    if !identities.iter().any(|identity| identity.pid == root_pid) {
        identities.push(ProcessIdentity {
            pid: root_pid,
            start_time: root_process.start_time(),
            depth: 0,
        });
    }
    identities.sort_by_key(|identity| identity.depth);
    identities
}

/// Refresh only the already-identified PIDs into a **freshly built** `System`.
///
/// The `System` is constructed per call rather than reused across poll
/// iterations. sysinfo 0.32's macOS refresh path for a PID the `System` has
/// already recorded never re-reads `pbi_status` (`process_status` is assigned
/// only by `create_new_process`) and never evicts a zombie (its liveness probe
/// is `kill(pid, 0)`, which succeeds for one). A process first observed while
/// running therefore keeps reporting a live status forever, so
/// `surviving_processes_from` would report a killed-but-unreaped child as a
/// survivor. Only a `System` that has not seen the PID reads its live status.
/// See the same note on `ah_daemon::test_support::refresh_known_processes`.
fn refresh_identity_processes(identities: &[ProcessIdentity]) -> System {
    let mut system = System::new();
    let pids = identities
        .iter()
        .map(|identity| SysPid::from_u32(identity.pid))
        .collect::<Vec<_>>();
    if pids.is_empty() {
        return system;
    }
    // Test harness: inspects the processes it started, statuses included (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::new(),
    );
    system
}

fn surviving_processes_from(
    system: &System,
    identities: &[ProcessIdentity],
) -> Vec<ProcessIdentity> {
    identities
        .iter()
        .copied()
        .filter(|identity| {
            system.process(SysPid::from_u32(identity.pid)).is_some_and(|process| {
                process.start_time() == identity.start_time
                    && process.status() != ProcessStatus::Zombie
            })
        })
        .collect()
}

#[cfg(test)]
fn surviving_processes(identities: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
    let system = refresh_identity_processes(identities);
    surviving_processes_from(&system, identities)
}

fn signal_processes(identities: &[ProcessIdentity], signal: ProcessSignal) {
    let system = refresh_identity_processes(identities);
    for identity in identities {
        if identity.pid <= 1 || identity.pid == std::process::id() {
            warn!(
                pid = identity.pid,
                ?signal,
                "refusing unsafe mock-multiplexer signal target"
            );
            continue;
        }
        let Some(process) = system.process(SysPid::from_u32(identity.pid)) else {
            continue;
        };
        if process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
        {
            let _ = process.kill_with(signal);
        }
    }
}

fn wait_for_processes(identities: &[ProcessIdentity], timeout: Duration) -> Vec<ProcessIdentity> {
    let deadline = Instant::now() + timeout;
    loop {
        let system = refresh_identity_processes(identities);
        let survivors = surviving_processes_from(&system, identities);
        if survivors.is_empty() || Instant::now() >= deadline {
            return survivors;
        }
        std::thread::sleep(PROCESS_POLL_INTERVAL);
    }
}

/// Mock multiplexer that spawns real processes without terminal UI
///
/// This is useful for testing the LocalTaskManager harness infrastructure
/// including the full event flow from spawned agents. Unlike a real multiplexer,
/// processes are spawned as detached children without terminal attachment.
#[derive(Clone)]
pub struct MockMultiplexer {
    /// Shared state for tracking operations
    state: Arc<Mutex<MockState>>,
}

#[derive(Default)]
struct MockState {
    next_window_id: usize,
    next_pane_id: usize,
    windows: Vec<String>,
    panes: Vec<String>,
    commands: Vec<String>,
    /// Map from pane_id to spawned child process
    processes: HashMap<String, Child>,
}

impl MockMultiplexer {
    /// Create a new mock multiplexer
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState::default())),
        }
    }

    /// Get the list of commands that were executed (for testing)
    #[allow(dead_code)]
    pub fn commands(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        state.commands.clone()
    }

    /// Get the number of running processes
    #[allow(dead_code)]
    pub fn process_count(&self) -> usize {
        let state = self.state.lock().unwrap();
        state.processes.len()
    }

    /// Kill all spawned processes and wait for them to terminate
    pub fn kill_all_processes(&self) -> Result<Vec<u32>> {
        let mut state = self.state.lock().unwrap();
        let mut terminated = Vec::new();
        let mut errors = Vec::new();
        for (pane_id, mut child) in state.processes.drain() {
            let root_pid = child.id();
            let identities = snapshot_process_tree(root_pid);
            if identities.is_empty() {
                errors.push(format!(
                    "pane {pane_id} root PID {root_pid} was not inspectable before cleanup"
                ));
            }
            terminated.extend(identities.iter().map(|identity| identity.pid));
            info!(
                pane_id,
                root_pid,
                descendants = identities.len().saturating_sub(1),
                "terminating mock pane process tree"
            );

            signal_processes(&identities, ProcessSignal::Term);
            let survivors = wait_for_processes(&identities, PROCESS_GRACE_PERIOD);
            if !survivors.is_empty() {
                let mut deepest_first = survivors;
                deepest_first.sort_by_key(|identity| std::cmp::Reverse(identity.depth));
                signal_processes(&deepest_first, ProcessSignal::Kill);
                let survivors = wait_for_processes(&deepest_first, PROCESS_GRACE_PERIOD);
                if !survivors.is_empty() {
                    errors.push(format!(
                        "pane {pane_id} left process IDs {:?} alive",
                        survivors.iter().map(|identity| identity.pid).collect::<Vec<_>>()
                    ));
                }
            }

            // The shell wrapper is our direct child. Ensure it is dead before
            // the blocking reap, including the process-inspection failure path.
            match child.try_wait() {
                Ok(Some(status)) => {
                    debug!("Process for pane {} exited with: {}", pane_id, status);
                }
                Ok(None) => {
                    let kill_error = child.kill().err();
                    match child.wait_timeout(PROCESS_GRACE_PERIOD) {
                        Ok(Some(status)) => {
                            debug!("Process for pane {} exited with: {}", pane_id, status);
                        }
                        Ok(None) => {
                            let detail = kill_error
                                .map(|error| format!("; kill failed: {error}"))
                                .unwrap_or_default();
                            errors.push(format!(
                                "process for pane {pane_id} did not exit within {:?} after forced termination{detail}",
                                PROCESS_GRACE_PERIOD
                            ));
                        }
                        Err(error) => errors.push(format!(
                            "failed to wait for process for pane {pane_id} after forced termination: {error}"
                        )),
                    }
                }
                Err(error) => {
                    let inspect_error = error;
                    let _ = child.kill();
                    let reap_result = child.wait_timeout(PROCESS_GRACE_PERIOD);
                    errors.push(format!(
                        "failed to inspect process for pane {pane_id} before reap: {inspect_error}; bounded reap result: {reap_result:?}"
                    ));
                }
            }
        }
        terminated.sort_unstable();
        terminated.dedup();
        if errors.is_empty() {
            Ok(terminated)
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }

    /// Spawn a command using the platform shell
    ///
    /// On Unix, the command is executed via `sh -c` to support shell syntax.
    /// On Windows, the command string is parsed into arguments and executed
    /// directly (without a shell) because `cmd /c` doesn't understand the
    /// single-quote quoting that `shell_words` / `shell-escape` produce.
    fn spawn_command(
        cmd: &str,
        cwd: Option<&std::path::Path>,
        env: Option<&[(String, String)]>,
    ) -> Result<Child, std::io::Error> {
        info!("MockMultiplexer: spawning command: {}", cmd);

        let mut command;
        #[cfg(windows)]
        {
            // Parse the command string into arguments directly.
            // The command strings use single-quote quoting (Unix shell style)
            // which cmd.exe doesn't understand, so we split and exec directly.
            let args = shell_words::split(cmd).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Failed to parse command string: {}", e),
                )
            })?;
            if args.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Empty command string",
                ));
            }
            command = std::process::Command::new(&args[0]);
            command.args(&args[1..]);
        }
        #[cfg(not(windows))]
        {
            command = std::process::Command::new("sh");
            command.args(["-c", cmd]);
        }
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit()); // Temporarily inherit stderr for debugging

        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }

        if let Some(env) = env {
            for (key, value) in env {
                command.env(key, value);
            }
        }

        command.spawn()
    }
}

impl Default for MockMultiplexer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MockMultiplexer {
    fn drop(&mut self) {
        // Only clean up if we're the last reference to the state
        // (Arc strong_count == 1 means we're the only owner)
        if Arc::strong_count(&self.state) == 1 {
            debug!("MockMultiplexer: cleaning up spawned processes on drop");
            if let Err(error) = self.kill_all_processes() {
                warn!(%error, "failed to clean up mock multiplexer process trees");
            }
        }
    }
}

impl Multiplexer for MockMultiplexer {
    fn id(&self) -> &'static str {
        "mock"
    }

    fn is_available(&self) -> bool {
        // Always available for testing
        true
    }

    fn version(&self) -> Option<String> {
        Some("1.0.0-mock".to_string())
    }

    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        let init_command = opts.init_command.map(str::to_string);
        let cwd = opts.cwd.map(|p| p.to_path_buf());
        let env = opts.env.map(|pairs| {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<Vec<_>>()
        });

        let (window_id, title) = {
            let mut state = self.state.lock().unwrap();
            let window_id = format!("mock-window-{}", state.next_window_id);
            state.next_window_id += 1;
            state.windows.push(window_id.clone());
            // Simulate that each window starts with a single pane.
            state.panes.push(window_id.clone());

            let title = opts.title.unwrap_or("untitled");
            state.commands.push(format!(
                "open_window(title={}, init_cmd={})",
                title,
                opts.init_command.unwrap_or("")
            ));

            (window_id, title.to_string())
        };

        if let Some(command) = init_command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            match Self::spawn_command(command, cwd.as_deref(), env.as_deref()) {
                Ok(child) => {
                    info!(
                        "MockMultiplexer: spawned init_command process {} for window {} ({})",
                        child.id(),
                        window_id,
                        title
                    );
                    let mut state = self.state.lock().unwrap();
                    state.processes.insert(window_id.clone(), child);
                }
                Err(e) => {
                    warn!(
                        "MockMultiplexer: failed to spawn init_command '{}' for window {}: {}",
                        command, window_id, e
                    );
                }
            }
        }

        Ok(window_id)
    }

    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        _target: Option<&PaneId>,
        dir: SplitDirection,
        _percent: Option<u8>,
        _opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        let mut state = self.state.lock().unwrap();
        let pane_id = format!("mock-pane-{}", state.next_pane_id);
        state.next_pane_id += 1;
        state.panes.push(pane_id.clone());

        let cmd = initial_cmd.unwrap_or("");
        state.commands.push(format!("split_pane(dir={:?}, cmd={})", dir, cmd));

        // If a command is provided, actually spawn it
        // This enables testing the full event flow from spawned agents
        if let Some(command) = initial_cmd {
            if !command.is_empty() {
                match Self::spawn_command(command, None, None) {
                    Ok(child) => {
                        info!(
                            "MockMultiplexer: spawned process {} for pane {}",
                            child.id(),
                            pane_id
                        );
                        state.processes.insert(pane_id.clone(), child);
                    }
                    Err(e) => {
                        warn!(
                            "MockMultiplexer: failed to spawn command '{}': {}",
                            command, e
                        );
                        // Don't fail - still return the pane_id for recording
                        // The test will detect missing events if needed
                    }
                }
            }
        }

        Ok(pane_id)
    }

    fn run_command(
        &self,
        pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        let mut state = self.state.lock().unwrap();
        state.commands.push(format!("run_command(pane={}, cmd={})", pane, cmd));
        Ok(())
    }

    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        let mut state = self.state.lock().unwrap();
        state.commands.push(format!("send_text(pane={}, text={})", pane, text));
        Ok(())
    }

    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        let mut state = self.state.lock().unwrap();
        state.commands.push(format!("focus_window({})", window));
        Ok(())
    }

    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        let mut state = self.state.lock().unwrap();
        state.commands.push(format!("focus_pane({})", pane));
        Ok(())
    }

    fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        let state = self.state.lock().unwrap();
        Ok(state.windows.clone())
    }

    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        let state = self.state.lock().unwrap();
        Ok(state.panes.clone())
    }

    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        // Return the first pane if any exist
        let state = self.state.lock().unwrap();
        Ok(state.panes.first().cloned())
    }

    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        // Return the first window if any exist
        let state = self.state.lock().unwrap();
        Ok(state.windows.first().cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests MockMultiplexer window and pane operations record commands.
    #[test]
    fn test_mock_multiplexer_basic_operations() {
        let mux = MockMultiplexer::new();

        assert!(mux.is_available());
        assert_eq!(mux.id(), "mock");

        let opts = WindowOptions {
            title: Some("test-window"),
            ..Default::default()
        };

        let window_id = mux.open_window(&opts).unwrap();
        assert!(window_id.starts_with("mock-window-"));

        let pane_id = mux
            .split_pane(
                Some(&window_id),
                None,
                SplitDirection::Horizontal,
                Some(50),
                &CommandOptions::default(),
                Some("echo hello"),
            )
            .unwrap();

        assert!(pane_id.starts_with("mock-pane-"));

        let commands = mux.commands();
        assert_eq!(commands.len(), 2);
        assert!(commands[0].contains("open_window"));
        assert!(commands[1].contains("split_pane"));
    }

    /// Tests split_pane with command spawns real process and tracks count.
    #[test]
    fn test_mock_multiplexer_spawns_processes() {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/mock_multiplexer");
        std::fs::create_dir_all(&log_dir).expect("create mock multiplexer test log directory");
        let log_path = log_dir.join(format!(
            "running-process-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log_path, "test=test_mock_multiplexer_spawns_processes\n")
            .expect("create unique mock multiplexer cleanup log");
        let log_hint = || {
            let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", log_path.display())
        };

        let mux = MockMultiplexer::new();

        // Keep the process alive so cleanup, rather than natural exit, owns the reap.
        let pane_id = mux
            .split_pane(
                None,
                None,
                SplitDirection::Vertical,
                None,
                &CommandOptions::default(),
                Some("sleep 30"),
            )
            .unwrap_or_else(|error| panic!("spawn mock pane process: {error}; {}", log_hint()));

        assert!(pane_id.starts_with("mock-pane-"));

        // Verify process was spawned
        assert_eq!(
            mux.process_count(),
            1,
            "Should have spawned 1 process; {}",
            log_hint()
        );
        let identities = {
            let state = mux.state.lock().expect("lock mock multiplexer state");
            let child = state
                .processes
                .get(&pane_id)
                .expect("spawned pane must retain its child handle");
            snapshot_process_tree(child.id())
        };
        assert!(
            !identities.is_empty(),
            "spawned pane root must be inspectable; {}",
            log_hint()
        );
        let targeted_system = refresh_identity_processes(&identities);
        let caller_pid = SysPid::from_u32(std::process::id());
        assert!(
            targeted_system.process(caller_pid).is_none(),
            "known-process refresh must not scan unrelated caller PID {}; {}",
            caller_pid.as_u32(),
            log_hint()
        );

        let cleanup_started = Instant::now();
        let cleanup_result = mux.kill_all_processes();
        let cleanup_elapsed = cleanup_started.elapsed();
        let survivors = surviving_processes(&identities)
            .into_iter()
            .map(|identity| identity.pid)
            .collect::<Vec<_>>();
        std::fs::write(
            &log_path,
            format!(
                "test=test_mock_multiplexer_spawns_processes\ntracked={:?}\ntargeted_processes={}\ncleanup_elapsed={cleanup_elapsed:?}\ncleanup_result={cleanup_result:?}\nsurvivors={survivors:?}\n",
                identities.iter().map(|identity| identity.pid).collect::<Vec<_>>(),
                targeted_system.processes().len(),
            ),
        )
        .expect("write mock multiplexer cleanup diagnostics");

        cleanup_result.unwrap_or_else(|error| {
            panic!(
                "clean up mock multiplexer process tree: {error}; {}",
                log_hint()
            )
        });
        assert!(
            cleanup_elapsed < PROCESS_GRACE_PERIOD * 3,
            "mock multiplexer cleanup exceeded its bounded termination budget ({cleanup_elapsed:?}); {}",
            log_hint()
        );
        assert!(
            survivors.is_empty(),
            "mock multiplexer left tracked processes alive: {survivors:?}; {}",
            log_hint()
        );
        assert_eq!(
            mux.process_count(),
            0,
            "Processes should be cleaned up; {}",
            log_hint()
        );
    }

    /// Verifies split_pane without command does not spawn process.
    #[test]
    fn test_mock_multiplexer_no_spawn_without_cmd() {
        let mux = MockMultiplexer::new();

        // Split pane without a command
        let _pane_id = mux
            .split_pane(
                None,
                None,
                SplitDirection::Vertical,
                None,
                &CommandOptions::default(),
                None,
            )
            .unwrap();

        // No process should be spawned
        assert_eq!(mux.process_count(), 0, "Should not spawn without command");
    }
}
