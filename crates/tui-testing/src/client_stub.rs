// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows/non-Unix stub for the TUI testing client.

use anyhow::{Result, bail};

/// Stub client for non-Unix platforms.
pub struct TuiTestClient;

impl TuiTestClient {
    pub async fn connect(_uri: &str) -> Result<Self> {
        bail!("tui-testing IPC client is currently supported only on Unix platforms")
    }

    pub async fn request_screenshot(&mut self, _label: &str) -> Result<()> {
        bail!("tui-testing IPC client is currently supported only on Unix platforms")
    }

    pub async fn ping(&mut self) -> Result<()> {
        bail!("tui-testing IPC client is currently supported only on Unix platforms")
    }

    pub async fn request_exit(&mut self, _exit_code: i32) -> Result<()> {
        bail!("tui-testing IPC client is currently supported only on Unix platforms")
    }
}
