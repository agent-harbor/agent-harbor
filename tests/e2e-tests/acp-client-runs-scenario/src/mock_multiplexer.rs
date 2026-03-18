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
use std::collections::HashMap;
use std::process::Child;
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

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
    pub fn kill_all_processes(&self) {
        let mut state = self.state.lock().unwrap();
        for (pane_id, mut child) in state.processes.drain() {
            info!("Killing process for pane {}", pane_id);
            if let Err(e) = child.kill() {
                warn!("Failed to kill process for pane {}: {}", pane_id, e);
            }
            // Wait for the process to prevent zombies
            match child.wait() {
                Ok(status) => debug!("Process for pane {} exited with: {}", pane_id, status),
                Err(e) => warn!("Failed to wait for process {}: {}", pane_id, e),
            }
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
            self.kill_all_processes();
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
        let mux = MockMultiplexer::new();

        // Spawn a process that sleeps briefly
        let pane_id = mux
            .split_pane(
                None,
                None,
                SplitDirection::Vertical,
                None,
                &CommandOptions::default(),
                Some("sleep 0.1"),
            )
            .unwrap();

        assert!(pane_id.starts_with("mock-pane-"));

        // Verify process was spawned
        assert_eq!(mux.process_count(), 1, "Should have spawned 1 process");

        // Wait a bit for the process to complete
        std::thread::sleep(std::time::Duration::from_millis(200));

        // Kill all processes (the sleep should already be done, but cleanup anyway)
        mux.kill_all_processes();
        assert_eq!(mux.process_count(), 0, "Processes should be cleaned up");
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
