// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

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
async fn scenario_emacs_remote_branch_import() -> Result<()> {
    configure_short_socket_dir()?;
    let mut source = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    let mut receiver = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    source.health_check().await?;
    receiver.health_check().await?;

    let remote = create_remote_branch(source.daemon_base_url(), "emacs").await?;
    let import_url = format!(
        "agent-harbor://fs/branch/{}?host={}",
        url_escape(&remote.branch_id),
        url_escape(source.daemon_base_url())
    );
    let state = run_emacs_json(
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
         (status (agent-harbor-rest-branch-status-raw branch-id)))
    (agent-harbor-e2e-print-json
     `((result . ,result)
       (readText . ,read-text)
       (status . ,status)
       (defaultDirectory . ,default-directory)))))
"#,
            url_json = serde_json::to_string(&import_url)?,
        ),
    )
    .await?;

    let mount_path = state["result"]["mountPath"]
        .as_str()
        .context("Emacs result should include mountPath")?;
    assert_eq!(
        state["result"]["branchId"].as_str(),
        Some(remote.branch_id.as_str())
    );
    assert_eq!(
        state["readText"].as_str(),
        Some("remote branch import ok\nsource=loopback\n"),
        "Emacs should read through the imported mount: {state}"
    );
    assert!(
        state["status"]["import"]["verifiedBlobs"]
            .as_array()
            .context("verifiedBlobs should be an array")?
            .iter()
            .any(|blob| blob["hash"].as_str() == Some(remote.remote_hash.as_str())),
        "lazy-fetch evidence should include the read blob hash: {state}, remote={remote:?}"
    );
    assert!(
        state["status"]["import"]["sourceBlobRequests"].as_u64().unwrap_or_default() >= 1,
        "read should fetch at least one source blob: {state}"
    );
    assert!(Path::new(mount_path).join("imports/offline.txt").exists());

    source.shutdown().await?;
    let offline = run_emacs_json(
        &receiver,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (require 'agent-harbor-uri)
  (condition-case err
      (agent-harbor-uri-open {url_json})
    (error (setq agent-harbor-uri-last-error (error-message-string err))))
  (agent-harbor-e2e-print-json
   `((lastError . ,agent-harbor-uri-last-error))))
"#,
            url_json = serde_json::to_string(&import_url)?,
        ),
    )
    .await?;
    assert!(
        offline["lastError"]
            .as_str()
            .is_some_and(|err| err.contains("source manifest") || err.contains("fetch")),
        "source-daemon-offline error should be surfaced clearly: {offline}"
    );

    receiver.shutdown().await?;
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
        json!({"workspacePath": workspace, "name": format!("m31-{name}-source")}),
    )
    .await?;
    let branch: Value = post_json(
        &client,
        base_url,
        "/api/v1/branches",
        json!({"fromSnapshot": snapshot["id"], "name": format!("m31-{name}-remote")}),
    )
    .await?;
    let branch_id = branch["id"].as_str().context("branch response should include id")?.to_string();
    let manifest = get_json(
        &client,
        base_url,
        &format!(
            "/api/v1/agentfs/branches/{}/manifest",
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
        .or_else(|_| std::env::var("UID").map(|uid| format!("/run/user/{uid}")))
        .unwrap_or_else(|_| "/dev/shm".to_string());
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(format!(
        "m31-emacs-{name}-{}",
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(workspace.join("imports"))
        .with_context(|| format!("creating {}", workspace.display()))?;
    std::fs::write(
        workspace.join("imports").join("remote.txt"),
        "remote branch import ok\nsource=loopback\n",
    )?;
    std::fs::write(
        workspace.join("imports").join("offline.txt"),
        "requires source daemon\n",
    )?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn configure_short_socket_dir() -> Result<()> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| std::env::var("UID").map(|uid| format!("/run/user/{uid}")))
        .unwrap_or_else(|_| "/dev/shm".to_string());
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
