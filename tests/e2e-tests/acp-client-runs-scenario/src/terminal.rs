// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal operation handlers for test ACP client.
//!
//! Implements terminal lifecycle management (create, output, wait_for_exit, kill, release)
//! for the test harness. Extracted and adapted from `crates/ah-tui/src/acp_client.rs`.

use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::process::Child;
use tracing::debug;

/// Manager for terminal sessions in the test environment
pub struct TerminalManager {
    /// Active terminal processes
    terminals: HashMap<String, TerminalProcess>,

    /// Next terminal ID counter
    next_id: u64,
}

/// A running terminal process
struct TerminalProcess {
    /// Terminal ID
    _id: String,

    /// The spawned child process
    _child: Option<Child>,

    /// Command that was executed
    _command: String,

    /// Working directory
    _cwd: Option<PathBuf>,

    /// Captured output
    output: Vec<u8>,

    /// Whether the process has exited
    exited: bool,

    /// Exit code if available
    exit_code: Option<i32>,
}

impl TerminalManager {
    /// Create a new terminal manager
    pub fn new() -> Self {
        Self {
            terminals: HashMap::new(),
            next_id: 0,
        }
    }

    /// Create a new terminal session
    pub async fn create_terminal(
        &mut self,
        command: String,
        cwd: Option<PathBuf>,
        _env: HashMap<String, String>,
    ) -> Result<String> {
        let id = format!("term-{}", self.next_id);
        self.next_id += 1;

        debug!("Creating terminal {}: {}", id, command);

        // For now, store the command but don't actually spawn it
        // Real implementation would spawn and capture I/O
        let process = TerminalProcess {
            _id: id.clone(),
            _child: None,
            _command: command,
            _cwd: cwd,
            output: Vec::new(),
            exited: false,
            exit_code: None,
        };

        self.terminals.insert(id.clone(), process);
        Ok(id)
    }

    /// Get output from a terminal
    pub async fn get_output(&mut self, terminal_id: &str, limit: Option<usize>) -> Result<Vec<u8>> {
        if let Some(term) = self.terminals.get(terminal_id) {
            let output = &term.output;
            let result = if let Some(limit) = limit {
                output.iter().take(limit).copied().collect()
            } else {
                output.clone()
            };
            Ok(result)
        } else {
            Err(anyhow::anyhow!("Terminal not found: {}", terminal_id))
        }
    }

    /// Wait for terminal to exit
    pub async fn wait_for_exit(&mut self, terminal_id: &str) -> Result<Option<i32>> {
        if let Some(term) = self.terminals.get_mut(terminal_id) {
            if term.exited {
                return Ok(term.exit_code);
            }

            // For stub, mark as exited with success
            term.exited = true;
            term.exit_code = Some(0);
            Ok(Some(0))
        } else {
            Err(anyhow::anyhow!("Terminal not found: {}", terminal_id))
        }
    }

    /// Kill a running terminal
    pub async fn kill_terminal(&mut self, terminal_id: &str) -> Result<()> {
        if let Some(term) = self.terminals.get_mut(terminal_id) {
            if !term.exited {
                term.exited = true;
                term.exit_code = Some(-1);
            }
            Ok(())
        } else {
            Err(anyhow::anyhow!("Terminal not found: {}", terminal_id))
        }
    }

    /// Release terminal resources
    pub async fn release_terminal(&mut self, terminal_id: &str) -> Result<()> {
        if self.terminals.remove(terminal_id).is_some() {
            debug!("Released terminal: {}", terminal_id);
            Ok(())
        } else {
            Err(anyhow::anyhow!("Terminal not found: {}", terminal_id))
        }
    }
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}
