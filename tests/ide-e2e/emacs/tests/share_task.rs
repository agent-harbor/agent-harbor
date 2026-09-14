// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio as StdStdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_emacs_share_task() -> Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "Emacs AgentHarborFS share import tests require loaded macFUSE on macOS"
        );
    }
    configure_short_socket_dir()?;
    let mut source = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    let mut receiver = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    source.health_check().await?;
    receiver.health_check().await?;

    let remote = create_remote_branch(source.daemon_base_url(), "share-task").await?;
    let shared = run_emacs_json(
        &source,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (require 'agent-harbor-sidebar)
  (setq agent-harbor-rest-base-url {source_json})
  (setq agent-harbor-daemon-state 'connected)
  (setq agent-harbor-daemon-endpoint {source_json})
  (setq agent-harbor-sidebar--tasks
        (list '((id . "task-share-1")
                (prompt . "Share task from Emacs")
                (status . "completed"))))
  (setq agent-harbor-sidebar--task-sessions (make-hash-table :test 'equal))
  (puthash "task-share-1"
           (list `((id . "session-share-1")
                   (status . "completed")
                   (agentharborfsBranchId . ,{branch_json})))
           agent-harbor-sidebar--task-sessions)
  (setq agent-harbor-sidebar--selected-task-id "task-share-1")
  (with-current-buffer (get-buffer-create agent-harbor-buffer-name)
    (agent-harbor-sidebar-mode))
  (agent-harbor-sidebar-render)
  (with-current-buffer agent-harbor-buffer-name
    (goto-char (point-min))
    (search-forward "[Share Task]")
    (agent-harbor-sidebar-select-task))
  (agent-harbor-e2e-print-json
   `((lastShare . ,agent-harbor-sidebar-last-share)
     (state . ,(agent-harbor-test-side-panel-state)))))
"#,
            source_json = serde_json::to_string(source.daemon_base_url())?,
            branch_json = serde_json::to_string(&remote.branch_id)?,
        ),
    )
    .await?;
    let share_url = shared["lastShare"]["url"]
        .as_str()
        .context("Emacs share command should return lastShare.url")?;
    assert!(
        share_url.starts_with("agent-harbor://fs/branch/"),
        "Emacs share URL should be an AgentHarborFS branch URL: {shared}"
    );
    assert!(
        share_url.contains("token="),
        "Emacs share URL should include a scoped token: {shared}"
    );
    assert_eq!(
        shared["lastShare"]["branchId"].as_str(),
        Some(remote.branch_id.as_str()),
        "Emacs Share Task should scope the selected task branch: {shared}"
    );

    let imported = run_emacs_json(
        &receiver,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (require 'agent-harbor-uri)
  (agent-harbor-uri-open {url_json})
  (let* ((result agent-harbor-uri-last-result)
         (branch-id (cdr (assoc 'branchId result)))
         (mount-path (cdr (assoc 'mountPath result)))
         (read-text (with-temp-buffer
                      (insert-file-contents (expand-file-name "imports/remote.txt" mount-path))
                      (buffer-string)))
         (status (agent-harbor-rest-branch-status-raw branch-id))
         (manifest (agent-harbor-rest-agentharborfs-branch-manifest branch-id)))
    (agent-harbor-e2e-print-json
     `((result . ,result)
       (readText . ,read-text)
       (status . ,status)
       (manifest . ,manifest)))))
"#,
            url_json = serde_json::to_string(share_url)?,
        ),
    )
    .await?;

    assert_eq!(
        imported["readText"].as_str(),
        Some("remote branch import ok\nsource=loopback\n"),
        "opening the share URL on the second daemon should import the snapshot: {imported}"
    );
    let manifest_entries = imported["manifest"]["entries"]
        .as_array()
        .with_context(|| format!("manifest entries should be an array: {imported}"))?;
    assert!(
        manifest_entries
            .iter()
            .any(|entry| entry["path"].as_str() == Some("imports/remote.txt")
                && entry["hash"].as_str() == Some(remote.remote_hash.as_str())),
        "imported manifest should preserve the shared file hash: {imported}, remote={remote:?}"
    );
    let import = &imported["status"]["import"];
    assert!(
        import.is_object(),
        "full-AHR share import should expose import evidence: {imported}"
    );
    assert_eq!(
        import["sourceBlobRequests"].as_u64(),
        Some(0),
        "full-AHR share import must not lazy-fetch source blobs: {imported}"
    );
    assert!(
        import["localBlobHits"].as_u64().unwrap_or_default() > 0,
        "full-AHR share import should serve reads from receiver-local carried blobs: {imported}"
    );
    assert!(
        import["snapshotIndexEntries"].as_u64().unwrap_or_default() > 0,
        "full-AHR share import should expose snapshot index evidence: {imported}"
    );
    assert!(
        import["errors"].is_null() || import["errors"].as_array().is_some_and(Vec::is_empty),
        "full-AHR share import should not record lazy fetch errors: {imported}"
    );

    receiver.shutdown().await?;
    source.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct RemoteBranch {
    branch_id: String,
    remote_hash: String,
}

async fn create_remote_branch(base_url: &str, name: &str) -> Result<RemoteBranch> {
    let workspace = prepare_source_workspace(name)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building REST client")?;
    let snapshot: Value = post_json(
        &client,
        base_url,
        "/api/v1/snapshots",
        json!({"workspacePath": workspace, "name": format!("m45-{name}-source")}),
    )
    .await?;
    let branch: Value = post_json(
        &client,
        base_url,
        "/api/v1/branches",
        json!({"fromSnapshot": snapshot["id"], "name": format!("m45-{name}-remote")}),
    )
    .await?;
    let branch_id = branch["id"].as_str().context("branch response should include id")?.to_string();
    let manifest = get_json(
        &client,
        base_url,
        &format!(
            "/api/v1/agentharborfs/branches/{}/manifest",
            url_escape(&branch_id)
        ),
    )
    .await?;
    let remote_hash = manifest["entries"]
        .as_array()
        .context("manifest entries should be an array")?
        .iter()
        .find(|entry| entry["path"].as_str() == Some("imports/remote.txt"))
        .and_then(|entry| entry["hash"].as_str())
        .context("manifest should include imports/remote.txt hash")?
        .to_string();
    Ok(RemoteBranch {
        branch_id,
        remote_hash,
    })
}

async fn post_json(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
    body: Value,
) -> Result<Value> {
    let response = client
        .post(format!("{base_url}{path}"))
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    decode_json_response(response).await
}

async fn get_json(client: &reqwest::Client, base_url: &str, path: &str) -> Result<Value> {
    let response = client
        .get(format!("{base_url}{path}"))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    decode_json_response(response).await
}

async fn decode_json_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await.context("reading response body")?;
    if !status.is_success() {
        bail!("REST request failed with {status}: {text}");
    }
    serde_json::from_str(&text).context("parsing JSON response")
}

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let output = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("-L")
        .arg(&emacs_tests_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(StdStdio::piped())
        .stderr(StdStdio::piped())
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

fn prepare_source_workspace(name: &str) -> Result<String> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(format!(
        "m45-emacs-{name}-{}",
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(workspace.join("imports"))
        .with_context(|| format!("creating {}", workspace.display()))?;
    std::fs::write(
        workspace.join("imports").join("remote.txt"),
        "remote branch import ok\nsource=loopback\n",
    )?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn configure_short_socket_dir() -> Result<()> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let socket_dir = PathBuf::from(runtime_dir).join("ahs");
    std::fs::create_dir_all(&socket_dir)
        .with_context(|| format!("creating {}", socket_dir.display()))?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn scenario_path(name: &str) -> PathBuf {
    repo_root()
        .expect("repo root")
        .join("tests")
        .join("ide-e2e")
        .join("scenarios")
        .join(name)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}

fn url_escape(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}
