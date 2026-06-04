// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::Value;
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";

#[tokio::test]
async fn scenario_emacs_daemon_smoke() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;

    let value = run_emacs_json(
        &harness,
        r#"
(progn
  (require 'json)
  (require 'agent-harbor)
  (setq agent-harbor-daemon-poll-interval 0.1)
  (setq agent-harbor-daemon-probe-timeout 5.0)
  (agent-harbor)
  ;; 15 s window gives the discovery loop enough headroom for a single
  ;; probe to time out (5 s budget) and retry before this smoke test
  ;; declares the daemon disconnected under full-suite parallel load.
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (not (eq agent-harbor-daemon-state 'connected))
                (< (float-time) deadline))
      (accept-process-output nil 0.05)
      (sleep-for 0.05)))
  (let* ((buffer (get-buffer agent-harbor-buffer-name))
         (header (substring-no-properties
                  (with-current-buffer buffer (agent-harbor-header-line))))
         (header-installed (with-current-buffer buffer (not (null header-line-format))))
         (payload `((state . ,(symbol-name agent-harbor-daemon-state))
                    (header . ,header)
                    (headerInstalled . ,header-installed)
                    (endpoint . ,agent-harbor-daemon-endpoint)
                    (health . ,agent-harbor-daemon-last-health)
                    (capabilities . ,agent-harbor-daemon-last-capabilities)
                    (error . ,agent-harbor-daemon-last-error))))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode payload))
    (princ "\nAH_JSON_END\n")))
"#,
    )
    .await?;

    assert_eq!(value["state"], "connected", "Emacs daemon state: {value}");
    assert_eq!(value["header"], "AH ● connected", "header line: {value}");
    assert_eq!(
        value["headerInstalled"], true,
        "Agent Harbor buffer should install header-line-format"
    );
    assert_eq!(
        value["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Emacs should discover the harness daemon through the PID file"
    );
    assert_eq!(value["health"]["status"], "ok", "health probe: {value}");
    assert!(
        value["capabilities"]["mode"].is_string(),
        "capabilities probe should come from the real daemon: {value}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_emacs_rest_client_round_trip() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;

    let daemon_tasks = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building direct daemon HTTP client")?
        .get(format!("{}/api/v1/tasks", harness.daemon_base_url()))
        .send()
        .await
        .context("requesting daemon task list directly")?
        .error_for_status()
        .context("daemon task list returned non-success status")?
        .json::<Value>()
        .await
        .context("parsing direct daemon task list")?;
    let expected_ids = task_ids(&daemon_tasks)?;

    let value = run_emacs_json(
        &harness,
        r#"
(progn
  (require 'json)
  (require 'agent-harbor-daemon)
  (require 'agent-harbor-rest)
  (agent-harbor-daemon-refresh)
  (let* ((tasks (agent-harbor-rest-list-tasks))
         (ids (mapcar #'agent-harbor-task-id tasks))
         (statuses (mapcar #'agent-harbor-task-status tasks)))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode `((state . ,(symbol-name agent-harbor-daemon-state))
                          (endpoint . ,agent-harbor-daemon-endpoint)
                          (ids . ,(vconcat ids))
                          (statuses . ,(vconcat statuses))
                          (count . ,(length tasks)))))
    (princ "\nAH_JSON_END\n")))
"#,
    )
    .await?;

    assert_eq!(
        value["state"], "connected",
        "Emacs discovery failed: {value}"
    );
    assert_eq!(
        value["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Emacs REST client should use the discovered daemon"
    );
    assert_eq!(
        strings_from_array(&value["ids"])?,
        expected_ids,
        "Emacs task list should match the daemon task list"
    );
    assert_eq!(
        value["count"].as_u64(),
        Some(expected_ids.len() as u64),
        "Emacs should return one model per daemon task"
    );

    harness.shutdown().await?;
    Ok(())
}

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let output = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Emacs batch harness")?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(
            "Emacs exited with status {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            stdout,
            stderr
        );
    }
    extract_marked_json(&stdout).with_context(|| {
        format!("extracting marked JSON from Emacs stdout\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let start = stdout.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = stdout[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&stdout[start..end]).context("parsing Emacs JSON payload")
}

fn task_ids(value: &Value) -> Result<Vec<String>> {
    let tasks = value["tasks"]
        .as_array()
        .context("daemon task list response did not contain tasks[]")?;
    tasks
        .iter()
        .map(|task| {
            task["id"]
                .as_str()
                .map(ToOwned::to_owned)
                .context("task did not contain a string id")
        })
        .collect()
}

fn strings_from_array(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("value is not an array")?
        .iter()
        .map(|item| item.as_str().map(ToOwned::to_owned).context("array item is not a string"))
        .collect()
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}
