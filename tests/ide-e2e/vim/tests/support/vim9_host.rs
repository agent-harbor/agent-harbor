// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use ide_e2e_harness::Screen;
use ide_e2e_harness::host::EditorHost;
use ide_e2e_harness::page_objects::SIDE_PANEL_STATE_EXPR;
use serde_json::Value;
use tokio::process::Command;
use tui_testing::{TestedTerminalProgram, TuiTestRunner};

/// Vim 9 control-plane adapter using terminal input plus `--remote-expr`.
///
/// Scenario tests mostly run deterministic Vimscript batches, but this host is
/// the reusable page-object bridge required by the Vim 9 fallback design.
#[allow(dead_code)]
pub struct Vim9Host {
    servername: String,
    runner: TuiTestRunner,
}

#[allow(dead_code)]
impl Vim9Host {
    pub async fn spawn(
        servername: impl Into<String>,
        init_script: &Path,
        webui_pid_file: &Path,
        tmpdir: &Path,
    ) -> Result<Self> {
        let servername = servername.into();
        let mut runner = TestedTerminalProgram::new("vim")
            .args([
                "--clean".to_string(),
                "-Nu".to_string(),
                "NONE".to_string(),
                "-n".to_string(),
                "-N".to_string(),
                "--servername".to_string(),
                servername.clone(),
                "-S".to_string(),
                init_script.to_string_lossy().into_owned(),
            ])
            .width(100)
            .height(32)
            .env("AH_WEBUI_PID_FILE", webui_pid_file.to_string_lossy())
            .env("TMPDIR", tmpdir.to_string_lossy())
            .env_remove("AH_DAEMON_URL")
            .stderr(Stdio::null())
            .spawn()
            .await
            .context("spawning Vim 9 host")?;
        runner
            .wait_for_render(5_000, 50)
            .await
            .context("waiting for Vim 9 host to render")?;
        Ok(Self { servername, runner })
    }

    pub async fn remote_expr(&self, expr: &str) -> Result<String> {
        let output = Command::new("vim")
            .args(["--servername", &self.servername, "--remote-expr", expr])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .with_context(|| format!("running Vim --remote-expr {expr:?}"))?;
        if !output.status.success() {
            bail!(
                "vim --remote-expr failed with status {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.runner.send("\x1b:qa!\r").await?;
        self.settle_screen().await
    }

    fn remote_json_expr(expr: &str) -> String {
        if expr == SIDE_PANEL_STATE_EXPR {
            "json_encode(agent_harbor#side_panel_state())".to_string()
        } else {
            format!("json_encode({expr})")
        }
    }

    async fn settle_screen(&mut self) -> Result<()> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.runner.drain_output(50).await?;
        Ok(())
    }
}

#[async_trait]
impl EditorHost for Vim9Host {
    async fn keys(&mut self, keys: &str) -> Result<()> {
        self.runner.send(keys).await?;
        self.settle_screen().await
    }

    async fn execute(&mut self, command: &str) -> Result<()> {
        let translated = match command {
            "AgentHarbor" => "AgentHarbor".to_string(),
            "agent-harbor.timeline.toggle-auto-follow" => {
                "call agent_harbor#unsupported('timeline auto-follow toggle')".to_string()
            }
            command if command.starts_with("agent-harbor.timeline.expand-card") => {
                "call agent_harbor#unsupported('timeline card expansion')".to_string()
            }
            command if command.starts_with("agent-harbor.timeline.search") => {
                "call agent_harbor#unsupported('timeline search')".to_string()
            }
            other => other.to_string(),
        };
        self.runner.send(&format!("\x1b:{translated}\r")).await?;
        self.settle_screen().await
    }

    async fn eval_json(&mut self, expr: &str) -> Result<Value> {
        let json = self.remote_expr(&Self::remote_json_expr(expr)).await?;
        serde_json::from_str(&json).with_context(|| format!("parsing Vim 9 JSON eval: {json}"))
    }

    fn screen(&self) -> &Screen {
        self.runner.screen()
    }

    fn normalized_screen(&self) -> String {
        self.runner.screen_contents()
    }
}
