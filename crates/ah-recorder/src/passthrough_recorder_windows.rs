// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::pty_utils::PtyMasterHandle;
use anyhow::{Result, anyhow};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct PassthroughRecorderConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env_vars: Vec<(String, String)>,
    pub session_socket_path: Option<PathBuf>,
    pub pty_cols: u16,
    pub pty_rows: u16,
    pub out_file: Option<PathBuf>,
    pub brotli_q: u32,
    pub session_socket_max_frames: usize,
    pub session_socket_max_bytes: usize,
    pub follower_send_timeout_ms: u64,
    pub session_socket_grace_period_ms: u64,
    /// Optional buffer to capture output content (for programmatic retrieval).
    pub output_buffer: Option<Arc<Mutex<Vec<u8>>>>,
}

impl Default for PassthroughRecorderConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            env_vars: Vec::new(),
            session_socket_path: None,
            pty_cols: 120,
            pty_rows: 40,
            out_file: None,
            brotli_q: 4,
            session_socket_max_frames: 1024,
            session_socket_max_bytes: 4 * 1024 * 1024,
            follower_send_timeout_ms: 500,
            session_socket_grace_period_ms: 5000,
            output_buffer: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitStatus {
    pub code: Option<u32>,
}

impl ExitStatus {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

pub struct PassthroughRecorder {
    #[allow(dead_code)]
    config: PassthroughRecorderConfig,
}

impl PassthroughRecorder {
    pub async fn start(config: PassthroughRecorderConfig) -> Result<Self> {
        Ok(Self { config })
    }

    pub async fn from_pty_master(
        _master: PtyMasterHandle,
        config: PassthroughRecorderConfig,
    ) -> Result<Self> {
        Ok(Self { config })
    }

    pub async fn run(&mut self) -> Result<ExitStatus> {
        Err(anyhow!(
            "passthrough recorder is not supported on Windows in ah-recorder"
        ))
    }
}
