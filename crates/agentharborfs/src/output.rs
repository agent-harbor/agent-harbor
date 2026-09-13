// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command output types for AgentHarborFS mode operations.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// Result of executing a command through an AgentHarborFS mode.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    /// Exit code from the command (0 indicates success).
    pub exit_code: i32,

    /// Standard output from the command.
    pub stdout: Vec<u8>,

    /// Standard error from the command.
    pub stderr: Vec<u8>,

    /// Duration of command execution.
    pub duration: Duration,

    /// Working directory where the command was executed.
    pub working_dir: PathBuf,
}

impl CommandOutput {
    /// Returns true if the command exited successfully (exit code 0).
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// Returns stdout as a UTF-8 string, lossy converting invalid sequences.
    pub fn stdout_utf8(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Returns stderr as a UTF-8 string, lossy converting invalid sequences.
    pub fn stderr_utf8(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Result of `AgentHarborFsMode::setup()`, containing the working directory and mode-specific handles.
#[derive(Debug, Clone)]
pub struct SetupResult {
    /// Directory where test files should be created/accessed.
    ///
    /// - For InterposeMode: the base_dir (or temp dir if not specified)
    /// - For FuseMode: the FUSE mount point
    pub working_dir: PathBuf,

    /// Environment variables to set when running commands.
    ///
    /// - For InterposeMode: DYLD_INSERT_LIBRARIES, AGENTHARBORFS_INTERPOSE_SOCKET, etc.
    /// - For FuseMode: typically empty (filesystem is already mounted)
    pub env_vars: HashMap<String, String>,
}

impl SetupResult {
    /// Creates a new SetupResult with the given working directory and empty env vars.
    pub fn new(working_dir: PathBuf) -> Self {
        Self {
            working_dir,
            env_vars: HashMap::new(),
        }
    }

    /// Creates a new SetupResult with the given working directory and env vars.
    pub fn with_env(working_dir: PathBuf, env_vars: HashMap<String, String>) -> Self {
        Self {
            working_dir,
            env_vars,
        }
    }
}
