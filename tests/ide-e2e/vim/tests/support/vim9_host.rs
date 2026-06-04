// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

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

    pub async fn remote_expr(&mut self, expr: &str) -> Result<String> {
        // Vim's `--remote-expr` is a synchronous IPC: the client connects to
        // the server's clientserver socket, ships the expression, and waits
        // for the server to evaluate it inside its main event loop. If the
        // server is in the middle of executing a long-running Vimscript
        // command (e.g. the burst of `system('curl ...')` calls inside
        // `agent_harbor#refresh`), the expression cannot be evaluated yet
        // and `:help clientserver` documents that the client prints
        // `Send expression failed.` (E247 / E449) to stderr, leaves stdout
        // empty, and still exits 0.
        //
        // The Vim 9 fallback shim runs the panel refresh through several
        // sequential synchronous curl calls, each with its own daemon-side
        // timeout, so under contended CI / parallel-load the server can
        // stay mid-command for tens of seconds. Treat the busy signature
        // as transient: drain pending PTY output (so the server flushes
        // its previous frame and can return to the main loop) and retry
        // on a short backoff. The 30-second deadline comfortably covers
        // the worst-case panel refresh observed in CI (six sequential
        // curl calls × the plugin's 1500ms per-call timeout = 9 s, plus
        // PTY rendering and contention slack) so each `--remote-expr`
        // call from the outer poll loop either lands a real answer or
        // surfaces an unambiguous timeout, rather than masking a busy
        // server as JSON parse noise upstream.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            // Give the server a chance to finish whatever it was doing
            // before we try to reach it again. `drain_output` returns as
            // soon as the PTY goes idle for `idle_ms`, so this is bounded.
            self.runner.drain_output(20).await?;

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
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            // A non-empty stdout means the server evaluated the expression
            // (the result may itself be the empty string for valid Vim
            // expressions, but `json_encode(...)` always emits at least
            // `null`, `[]`, `{}`, or a quoted value, so stdout will never
            // legitimately be blank for the JSON-encoded selectors this
            // host emits).
            if !stdout.is_empty() {
                return Ok(stdout);
            }
            // Recognise the transient busy-server signature documented in
            // `:help E247` / `:help E449` (clientserver IPC failures the
            // client reports without a non-zero exit code).
            let busy = stderr.contains("Send expression failed.")
                || stderr.contains("No registered server named")
                || stderr.contains("E247")
                || stderr.contains("E449");
            if !busy {
                // The server replied with an empty stdout but no
                // recognised busy marker — treat that as a real protocol
                // breakage and surface it.
                bail!(
                    "vim --remote-expr {expr:?} returned empty stdout with no recognised busy \
                     marker on stderr: {stderr:?}"
                );
            }
            if Instant::now() >= deadline {
                bail!("vim --remote-expr {expr:?} stayed busy for 30s; last stderr: {stderr:?}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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
