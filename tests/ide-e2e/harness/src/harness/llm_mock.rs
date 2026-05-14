// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::fs::File as TokioFile;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

use super::resolve_or_build_workspace_binary;

const PORT_ANNOUNCEMENT_PREFIX: &str = "[llm-api-proxy] Server listening on port ";
const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_CHECK_INTERVAL: Duration = Duration::from_millis(200);

/// Real `llm-api-proxy test-server` process loaded with a scenario YAML.
pub struct LlmMockServer {
    child: Option<Child>,
    stdout_task: Option<JoinHandle<()>>,
    base_url: String,
    request_log_path: PathBuf,
}

impl LlmMockServer {
    pub async fn start(scenario_path: &Path, evidence_dir: &Path) -> Result<Self> {
        let binary = resolve_or_build_workspace_binary("llm-api-proxy")?;
        std::fs::create_dir_all(evidence_dir)
            .with_context(|| format!("creating evidence dir {}", evidence_dir.display()))?;

        let request_log_path = evidence_dir.join("llm-mock-requests.jsonl");
        let stderr = std::fs::File::create(evidence_dir.join("llm-mock.stderr.log"))
            .context("creating llm mock stderr log")?;

        let mut command = Command::new(binary);
        command
            .arg("test-server")
            .arg("--port")
            .arg("0")
            .arg("--scenario-file")
            .arg(scenario_path)
            .arg("--agent-type")
            .arg("mock-agent")
            .arg("--backend-style")
            .arg("anthropic")
            .arg("--request-log")
            .arg(&request_log_path)
            .arg("--log-body")
            .arg("--log-responses")
            .arg("--minimize-logs")
            .stdout(Stdio::piped())
            .stderr(stderr);

        let mut child = command
            .spawn()
            .with_context(|| format!("spawning llm-api-proxy for {}", scenario_path.display()))?;
        let stdout = child.stdout.take().context("capturing llm mock stdout")?;

        let (port, stdout_task) =
            discover_port_and_continue_logging(stdout, evidence_dir.join("llm-mock.stdout.log"))
                .await?;
        let mut server = Self {
            child: Some(child),
            stdout_task: Some(stdout_task),
            base_url: format!("http://127.0.0.1:{port}"),
            request_log_path,
        };
        server.wait_ready().await?;
        Ok(server)
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn health_url(&self) -> String {
        format!("{}/health", self.base_url)
    }

    pub fn request_log_path(&self) -> &Path {
        &self.request_log_path
    }

    pub async fn wait_ready(&mut self) -> Result<()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .context("building llm mock health client")?;
        let deadline = tokio::time::Instant::now() + HEALTH_CHECK_TIMEOUT;

        loop {
            if let Some(child) = self.child.as_mut() {
                if let Some(status) = child.try_wait().context("checking llm mock process")? {
                    bail!("llm mock exited before health check succeeded: {status}");
                }
            }

            match client.get(self.health_url()).send().await {
                Ok(response) if response.status().is_success() => {
                    info!(base_url = %self.base_url, "llm mock health check passed");
                    return Ok(());
                }
                Ok(response) => debug!(status = %response.status(), "llm mock health not ready"),
                Err(error) => debug!(%error, "llm mock health request failed"),
            }

            if tokio::time::Instant::now() >= deadline {
                bail!("llm mock did not become healthy at {}", self.health_url());
            }
            sleep(HEALTH_CHECK_INTERVAL).await;
        }
    }

    pub async fn check_health(&self) -> Result<()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .context("building llm mock health client")?;
        let response = client
            .get(self.health_url())
            .send()
            .await
            .with_context(|| format!("requesting llm mock health at {}", self.health_url()))?;
        if !response.status().is_success() {
            bail!(
                "llm mock health check returned non-success status {}",
                response.status()
            );
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        if let Some(task) = self.stdout_task.take() {
            task.abort();
            let _ = task.await;
        }
        Ok(())
    }
}

impl Drop for LlmMockServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            warn!("LlmMockServer dropped without shutdown; killing process");
            let _ = child.start_kill();
        }
        if let Some(task) = self.stdout_task.take() {
            task.abort();
        }
    }
}

async fn discover_port_and_continue_logging(
    stdout: ChildStdout,
    stdout_log_path: PathBuf,
) -> Result<(u16, JoinHandle<()>)> {
    let mut lines = BufReader::new(stdout).lines();
    let mut log = TokioFile::create(&stdout_log_path)
        .await
        .with_context(|| format!("creating {}", stdout_log_path.display()))?;

    let port = timeout(PORT_DISCOVERY_TIMEOUT, async {
        while let Some(line) = lines.next_line().await? {
            log.write_all(line.as_bytes()).await?;
            log.write_all(b"\n").await?;
            if let Some(port) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
                return port
                    .trim()
                    .parse::<u16>()
                    .with_context(|| format!("parsing llm mock port from `{line}`"));
            }
        }
        bail!("llm mock exited before announcing its listening port")
    })
    .await
    .context("timed out waiting for llm mock port announcement")??;

    let task = tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = log.write_all(line.as_bytes()).await;
            let _ = log.write_all(b"\n").await;
        }
    });

    Ok((port, task))
}
