// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock multiplexer for testing LocalTaskManager
//!
//! This module provides a minimal multiplexer implementation that doesn't
//! actually create windows or panes, but allows testing the LocalTaskManager
//! harness without requiring a real terminal multiplexer (tmux, kitty, etc).
//!
//! The mock multiplexer simply records the commands that would be executed
//! and allows tests to verify the harness infrastructure.

use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use std::sync::{Arc, Mutex};

/// Mock multiplexer that doesn't perform actual terminal operations
///
/// This is useful for unit testing the LocalTaskManager harness infrastructure
/// without requiring a real multiplexer to be installed and running.
#[derive(Clone)]
pub struct MockMultiplexer {
    /// Shared state for tracking operations
    state: Arc<Mutex<MockState>>,
}

#[derive(Debug, Default)]
struct MockState {
    next_window_id: usize,
    next_pane_id: usize,
    windows: Vec<String>,
    panes: Vec<String>,
    commands: Vec<String>,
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
}

impl Default for MockMultiplexer {
    fn default() -> Self {
        Self::new()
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
        let mut state = self.state.lock().unwrap();
        let window_id = format!("mock-window-{}", state.next_window_id);
        state.next_window_id += 1;
        state.windows.push(window_id.clone());

        let title = opts.title.unwrap_or("untitled");
        state.commands.push(format!("open_window(title={})", title));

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
}
