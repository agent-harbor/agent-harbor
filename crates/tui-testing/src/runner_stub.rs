// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows/non-Unix stubs for the TUI testing runner.

use anyhow::{Result, bail};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct TestedTerminalProgram {
    screenshots: PathBuf,
}

impl TestedTerminalProgram {
    pub fn new(_program: impl Into<String>) -> Self {
        Self {
            screenshots: std::env::temp_dir(),
        }
    }

    pub fn current_dir(self, _dir: impl Into<PathBuf>) -> Self {
        self
    }

    pub fn arg(self, _arg: impl Into<String>) -> Self {
        self
    }

    pub fn args<I, S>(self, _args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self
    }

    pub fn width(self, _width: u16) -> Self {
        self
    }

    pub fn height(self, _height: u16) -> Self {
        self
    }

    pub fn screenshots(mut self, dir: impl Into<PathBuf>) -> Self {
        self.screenshots = dir.into();
        self
    }

    pub fn stdout(self, _cfg: std::process::Stdio) -> Self {
        self
    }

    pub fn stderr(self, _cfg: std::process::Stdio) -> Self {
        self
    }

    pub fn stdin(self, _cfg: std::process::Stdio) -> Self {
        self
    }

    pub fn env(self, _key: impl Into<String>, _value: impl Into<String>) -> Self {
        self
    }

    pub fn env_remove(self, _key: impl Into<String>) -> Self {
        self
    }

    pub fn envs<I, K, V>(self, _vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self
    }

    pub async fn spawn(self) -> Result<TuiTestRunner> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn status(self) -> Result<std::process::ExitStatus> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn output(self) -> Result<std::process::Output> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }
}

pub struct TuiTestRunner {
    endpoint: String,
    screenshots: PathBuf,
    screen: vt100::Parser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrainOutputResult {
    pub bytes: usize,
    pub reached_idle: bool,
}

impl TuiTestRunner {
    pub async fn wait_for_exit(self) -> Result<i32> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub fn endpoint_uri(&self) -> &str {
        &self.endpoint
    }

    pub fn screenshot_dir(&self) -> &PathBuf {
        &self.screenshots
    }

    pub async fn send(&mut self, _s: &str) -> Result<()> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn send_control(&mut self, _c: char) -> Result<()> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn expect(&mut self, _pattern: &str) -> Result<()> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn read_and_parse(&mut self) -> Result<usize> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub fn child_is_alive(&mut self) -> bool {
        false
    }

    pub fn child_pid(&self) -> i32 {
        0
    }

    pub fn child_last_status(&self) -> Option<&str> {
        None
    }

    pub async fn drain_output(&mut self, _idle_ms: u64) -> Result<usize> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn drain_output_bounded(
        &mut self,
        _idle_ms: u64,
        _max_wait: Duration,
    ) -> Result<DrainOutputResult> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn wait_for_render(&mut self, _max_wait_ms: u64, _idle_ms: u64) -> Result<usize> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub fn screen_contents(&self) -> String {
        self.screen.screen().contents()
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.screen.screen()
    }

    pub fn resize(&mut self, _width: u16, _height: u16) -> Result<()> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn wait(&mut self) -> Result<()> {
        bail!("tui-testing runner is currently supported only on Unix platforms")
    }

    pub async fn get_screenshots(&self) -> HashMap<String, String> {
        HashMap::new()
    }
}
