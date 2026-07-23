// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const FILE_PATH: &str = "src/editable.txt";
const INITIAL: &str = "vim branchfs initial\n";
const SAVED: &str = "vim branchfs saved\n";
const VIM_BRANCHFS_FALLBACK_TIMEOUT: Duration = Duration::from_secs(180);
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[test]
fn vim_branchfs_timeout_leaves_nextest_editor_headroom() {
    assert!(
        VIM_BRANCHFS_FALLBACK_TIMEOUT < Duration::from_secs(360),
        "Vim BranchFS fallback timeout must stay below the host-interactive-e2e \
         nextest budget so the test can write its evidence log on failure"
    );
}

#[tokio::test]
async fn scenario_vim_branchfs_fallback_write_round_trip() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let setup = setup_branch(&harness, "vim-fallback-round-trip").await?;
    let uri = format!("agent-harbor://branch/{}/{}", setup.branch_id, FILE_PATH);

    let state = run_vim_json(
        &harness,
        &format!(
            r#"
call agent_harbor#setup({{'daemon': {{'probe_timeout_ms': 1000}}}})
execute 'edit ' .. fnameescape({uri_json})
let initial = join(getline(1, '$'), "\n") .. "\n"
silent %delete _
call setline(1, split({saved_json}, "\n"))
if getline('$') ==# ''
  silent $delete _
endif
write
bdelete!
execute 'edit ' .. fnameescape({uri_json})
let reopened = join(getline(1, '$'), "\n") .. "\n"
call writefile([json_encode({{
      \ 'initial': initial,
      \ 'reopened': reopened,
      \ 'modified': &modified,
      \ 'expectedHead': get(b:, 'agent_harbor_branchfs_expected_head', v:null),
      \ }})], g:agent_harbor_json_output_file)
qa!
"#,
            uri_json = serde_json::to_string(&uri)?,
            saved_json = serde_json::to_string(SAVED)?,
        ),
        "vim-branchfs-fallback.vim",
    )
    .await?;

    assert_eq!(state["initial"].as_str(), Some(INITIAL), "{state}");
    assert_eq!(state["reopened"].as_str(), Some(SAVED), "{state}");
    assert!(
        state["modified"] == false || state["modified"].as_i64() == Some(0),
        "{state}"
    );
    assert!(state["expectedHead"].as_str().is_some(), "{state}");
    assert_eq!(
        read_branch_file(&harness, &setup.branch_id, FILE_PATH).await?,
        SAVED.as_bytes()
    );

    harness.shutdown().await?;
    Ok(())
}

struct BranchSetup {
    branch_id: String,
}

async fn setup_branch(harness: &ScenarioHarness, name: &str) -> Result<BranchSetup> {
    let root = workspace_root(name)?;
    std::fs::create_dir_all(root.join("src"))?;
    std::fs::write(root.join(FILE_PATH), INITIAL)?;
    let task = post_task(harness, name, &root).await?;
    cancel_placeholder_task(harness, &task).await?;
    let base = create_snapshot(harness, &root, &task.session_id, None, "base").await?;
    let branch_id = create_branch(harness, &base, &task.session_id, name).await?;
    Ok(BranchSetup { branch_id })
}

struct PostedTask {
    task_id: String,
    session_id: String,
}

async fn post_task(harness: &ScenarioHarness, title: &str, workspace: &Path) -> Result<PostedTask> {
    let body = json!({
        "prompt": format!("Editor M51 Vim BranchFS setup: {title}"),
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "model": "test-model",
            "count": 1,
            "acpStdioLaunchCommand": { "binary": "true", "args": [] }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "labels": {
            "agentHarborTaskTitle": title,
            "agentHarbor.taskTitle": title
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    Ok(PostedTask {
        task_id: value["task_id"]
            .as_str()
            .context("task response did not include a task id")?
            .to_owned(),
        session_id: value["session_ids"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .context("task response did not include a startup session id")?
            .to_owned(),
    })
}

async fn cancel_placeholder_task(harness: &ScenarioHarness, task: &PostedTask) -> Result<()> {
    // The task exists only to establish the session ownership required by the
    // snapshot and branch APIs. Quiesce it before Vim starts BranchFS I/O so a
    // failed placeholder ACP launch cannot race the editor while the recorder
    // drains its terminal status updates under a saturated workspace run.
    let value = delete_json(harness, &format!("/api/v1/tasks/{}", task.task_id)).await?;
    let status = value["status"]
        .as_str()
        .context("task cancellation response did not include a status")?;
    anyhow::ensure!(
        matches!(status, "cancelled" | "unchanged"),
        "placeholder task cancellation returned {status}: {value}"
    );
    anyhow::ensure!(
        value["affectedSessions"].as_array().is_some_and(|sessions| sessions.iter().any(
            |session| {
                session["id"].as_str() == Some(task.session_id.as_str())
                    && session["status"].as_str() == Some("cancelled")
            }
        )) || value["skippedSessions"].as_array().is_some_and(|sessions| {
            sessions.iter().any(|session| {
                session["id"].as_str() == Some(task.session_id.as_str())
                    && session["status"]
                        .as_str()
                        .is_some_and(|status| matches!(status, "failed" | "cancelled"))
            })
        }),
        "placeholder session {} was absent from cancellation response: {value}",
        task.session_id
    );
    Ok(())
}

async fn create_snapshot(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
    branch_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let value = post_json(
        harness,
        "/api/v1/snapshots",
        &json!({
            "workspacePath": workspace,
            "sessionId": session_id,
            "branchId": branch_id,
            "name": name,
        }),
    )
    .await?;
    value["id"].as_str().map(ToOwned::to_owned).context("snapshot id")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<String> {
    let value = post_json(
        harness,
        "/api/v1/branches",
        &json!({
            "fromSnapshot": snapshot_id,
            "sessionId": session_id,
            "name": name,
        }),
    )
    .await?;
    value["id"].as_str().map(ToOwned::to_owned).context("branch id")
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let response = http_client()?
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await?;
    parse_response(response).await
}

async fn delete_json(harness: &ScenarioHarness, path: &str) -> Result<Value> {
    let response = http_client()?
        .delete(format!("{}{}", harness.daemon_base_url(), path))
        .send()
        .await?;
    parse_response(response).await
}

async fn read_branch_file(
    harness: &ScenarioHarness,
    branch_id: &str,
    path: &str,
) -> Result<Vec<u8>> {
    let response = http_client()?
        .get(format!(
            "{}/api/v1/branches/{}/files/{}",
            harness.daemon_base_url(),
            branch_id,
            urlencoding::encode(path)
        ))
        .send()
        .await?;
    let status = response.status();
    let bytes = response.bytes().await?.to_vec();
    if !status.is_success() {
        bail!(
            "GET branch file failed with {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    Ok(bytes)
}

async fn parse_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("request failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing response JSON: {text}"))
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
}

async fn run_vim_json(
    harness: &ScenarioHarness,
    vim_source: &str,
    script_name: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let script = harness.evidence_dir().join(script_name);
    let json_path = harness.evidence_dir().join(format!("{script_name}.json"));
    let log = harness.evidence_dir().join(format!("{script_name}.log"));
    let stdout_path = harness.evidence_dir().join(format!("{script_name}.stdout"));
    let stderr_path = harness.evidence_dir().join(format!("{script_name}.stderr"));
    std::fs::write(
        &script,
        format!(
            "set nomore\nlet g:agent_harbor_json_output_file = {}\nset runtimepath^={}\nruntime plugin/agent_harbor.vim\n{}",
            serde_json::to_string(&json_path)?,
            plugin_dir.to_string_lossy().replace(' ', "\\ "),
            vim_source
        ),
    )?;
    let stdout_file = std::fs::File::create(&stdout_path)?;
    let stderr_file = std::fs::File::create(&stderr_path)?;
    let mut child = Command::new("vim")
        .arg("--clean")
        .arg("-Nu")
        .arg("NONE")
        .arg("-n")
        .arg("-N")
        .arg("--not-a-term")
        .arg("-S")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true)
        .spawn()
        .context("spawning Vim BranchFS fallback harness")?;
    let status = match tokio::time::timeout(VIM_BRANCHFS_FALLBACK_TIMEOUT, child.wait()).await {
        Ok(result) => result?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            write_vim_process_log(&log, "timed out", &stdout_path, &stderr_path)?;
            bail!(
                "Vim BranchFS fallback timed out; log: {} ({} bytes)",
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
            );
        }
    };
    write_vim_process_log(&log, &status.to_string(), &stdout_path, &stderr_path)?;
    if !status.success() {
        bail!(
            "Vim exited with status {status}; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    let json_text = std::fs::read_to_string(&json_path).with_context(|| {
        format!(
            "reading Vim JSON payload {}; log: {} ({} bytes)",
            json_path.display(),
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    })?;
    serde_json::from_str(&json_text)
        .with_context(|| format!("parsing Vim JSON payload: {json_text}"))
}

fn write_vim_process_log(
    log: &Path,
    status: &str,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Result<()> {
    let stdout = std::fs::read_to_string(stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(stderr_path).unwrap_or_default();
    std::fs::write(
        log,
        format!("status: {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"),
    )?;
    Ok(())
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn workspace_root(name: &str) -> Result<PathBuf> {
    let path = repo_root()?.join(".tmp").join("m51-vim").join(format!(
        "{}-{}-{}",
        name,
        std::process::id(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}
