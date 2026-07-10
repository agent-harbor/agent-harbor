// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

use super::binaries::workspace_root;
use super::daemon::AhWebuiDaemon;
use super::evidence::{EvidenceBundleSummary, EvidenceInput, write_failure_evidence};
use super::llm_mock::LlmMockServer;

/// Identifies the REST/SSE surface exposed to editor hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestSurfaceKind {
    /// Production daemon discovered through Agent Harbor PID files.
    RealDaemon,
}

/// Shared scenario harness for editor E2E tests.
///
/// M1 owns lifecycle and evidence scaffolding. It starts the real LLM mock and
/// real `ah webui` daemon path, exposes only the daemon URL to editor hosts, and
/// records a compact evidence bundle contract for later editor-specific tests.
pub struct ScenarioHarness {
    scenario_path: PathBuf,
    scenario_name: String,
    evidence_dir: PathBuf,
    runtime_dir: PathBuf,
    llm_mock: LlmMockServer,
    daemon: AhWebuiDaemon,
    http: reqwest::Client,
    temp_dir: TempDir,
}

impl ScenarioHarness {
    pub async fn start(scenario_path: impl AsRef<Path>) -> Result<Self> {
        Self::start_with_daemon_config(scenario_path, None).await
    }

    pub async fn start_with_daemon_config(
        scenario_path: impl AsRef<Path>,
        daemon_config_toml: Option<&str>,
    ) -> Result<Self> {
        let scenario_path = scenario_path.as_ref().to_path_buf();
        let scenario = Scenario::from_file(&scenario_path)
            .with_context(|| format!("loading scenario YAML {}", scenario_path.display()))?;
        // Keep runtime sockets under a short pathname without sharing state:
        // tempdir_in still creates a fresh per-harness directory, and the daemon
        // below receives isolated HOME/XDG/AH_SOCKET_DIR values inside it.
        let temp_dir = tempfile::Builder::new()
            .prefix("ah-ide-e2e-")
            .tempdir_in(short_temp_base())
            .context("creating ScenarioHarness temp dir")?;
        let runtime_dir = temp_dir.path().join("runtime");
        let evidence_root = workspace_root()?.join("target").join("ide-e2e-evidence");
        let evidence_dir = evidence_root.join(format!(
            "{}-{}",
            sanitize_filename(&scenario.name),
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&evidence_dir)
            .with_context(|| format!("creating evidence dir {}", evidence_dir.display()))?;

        std::fs::copy(&scenario_path, evidence_dir.join("scenario.yaml"))
            .with_context(|| format!("copying scenario YAML {}", scenario_path.display()))?;

        let llm_mock = LlmMockServer::start(&scenario_path, &evidence_dir).await?;
        let daemon = match daemon_config_toml {
            Some(config) => {
                AhWebuiDaemon::start_with_user_config(&runtime_dir, &evidence_dir, Some(config))
                    .await?
            }
            None => AhWebuiDaemon::start(&runtime_dir, &evidence_dir).await?,
        };
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .context("building ScenarioHarness HTTP client")?;

        Ok(Self {
            scenario_path,
            scenario_name: scenario.name,
            evidence_dir,
            runtime_dir,
            llm_mock,
            daemon,
            http,
            temp_dir,
        })
    }

    pub fn scenario_name(&self) -> &str {
        &self.scenario_name
    }

    pub fn scenario_path(&self) -> &Path {
        &self.scenario_path
    }

    pub fn daemon_base_url(&self) -> &str {
        self.daemon.base_url()
    }

    pub fn daemon_pid(&self) -> u32 {
        self.daemon.pid()
    }

    pub fn daemon_liveness_summary(&self) -> String {
        self.daemon.liveness_summary()
    }

    pub fn daemon_pid_file(&self) -> &Path {
        self.daemon.pid_file()
    }

    pub fn webui_pid_file(&self) -> &Path {
        self.daemon.webui_pid_file()
    }

    pub fn llm_mock_base_url(&self) -> &str {
        self.llm_mock.base_url()
    }

    pub fn llm_mock_health_url(&self) -> String {
        self.llm_mock.health_url()
    }

    pub fn llm_mock_request_log_path(&self) -> &Path {
        self.llm_mock.request_log_path()
    }

    pub fn evidence_dir(&self) -> &Path {
        &self.evidence_dir
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub fn temp_dir(&self) -> &Path {
        self.temp_dir.path()
    }

    pub fn rest_surface_kind(&self) -> RestSurfaceKind {
        RestSurfaceKind::RealDaemon
    }

    pub async fn health_check(&self) -> Result<()> {
        self.daemon.wait_ready().await?;
        self.llm_mock.check_health().await
    }

    /// Post the single kickoff prompt used by scenario tests.
    ///
    /// The current daemon path does not expose a `webui` flag for setting a
    /// default LLM provider, so the kickoff request carries the mock LLM URL
    /// explicitly. Agent activity still flows through the production REST task
    /// path; only LLM responses are mocked.
    pub async fn post_kickoff_prompt(&self, prompt: &str, workspace_path: &Path) -> Result<Value> {
        let url = format!("{}/api/v1/tasks", self.daemon_base_url());
        let body = json!({
            "prompt": prompt,
            "taskExecutor": { "engine": "agent-harbor" },
            "llmProvider": {
                "apiStyle": "anthropic",
                "baseUrl": self.llm_mock_base_url(),
                "apiKey": "test-key-manager_agent"
            },
            "workspace_path": workspace_path.to_string_lossy(),
        });

        let response = self
            .http
            .post(url)
            .json(&body)
            .send()
            .await
            .context("posting scenario kickoff prompt")?;
        let status = response.status();
        let text = response.text().await.context("reading kickoff response")?;
        if !status.is_success() {
            anyhow::bail!("kickoff prompt failed with status {status}: {text}");
        }
        serde_json::from_str(&text).context("parsing kickoff response JSON")
    }

    pub fn write_failure_evidence(&self, input: EvidenceInput) -> Result<EvidenceBundleSummary> {
        write_failure_evidence(
            &self.evidence_dir,
            &self.scenario_path,
            &self.evidence_dir.join("daemon.log"),
            self.llm_mock_request_log_path(),
            input,
        )
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        let daemon_result = self.daemon.shutdown().await;
        let llm_result = self.llm_mock.shutdown().await;
        daemon_result?;
        llm_result
    }
}

fn short_temp_base() -> PathBuf {
    // This selects only the parent directory for a later unique TempDir. The
    // short path avoids Unix socket-length failures on macOS and Linux while
    // preserving isolation from the user's environment and other suite runs.
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let path = PathBuf::from(runtime_dir);
        if path.is_dir() && path.as_os_str().len() < 64 {
            return path;
        }
    }

    if cfg!(target_os = "linux") {
        if let Ok(uid) = std::env::var("UID") {
            let path = PathBuf::from(format!("/run/user/{uid}"));
            if path.is_dir() && path.as_os_str().len() < 64 {
                return path;
            }
        }
    }

    PathBuf::from("/tmp")
}

fn sanitize_filename(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "scenario".to_string()
    } else {
        sanitized
    }
}
