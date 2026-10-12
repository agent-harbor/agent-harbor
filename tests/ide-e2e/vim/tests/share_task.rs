// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const JSON_END_TOKEN: &str = "AH_JSON_END";
const NEOVIM_HARNESS_TIMEOUT: Duration = Duration::from_secs(60);
const SHARED_CONTENT: &str = "neovim share import ok\nsource=sidebar-row\n";

#[tokio::test]
async fn scenario_neovim_share_task() -> Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "Neovim AgentHarborFS share import tests require loaded macFUSE on macOS"
        );
    }
    configure_short_socket_dir()?;
    let mut source = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    let mut receiver = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    source.health_check().await?;
    receiver.health_check().await?;
    let task = create_shareable_task(&source).await?;

    let lua = r#"
local ah = require("agent-harbor")
ah.setup({
  daemon = {
    poll_interval_ms = 100,
    probe_timeout_ms = 5000,
    auto_start = false,
  },
  panel = {
    refresh_interval_ms = 100,
    history_limit = 200,
    mode = "split",
  },
})

vim.cmd("AgentHarbor")
local panel = require("agent-harbor.panel")
local test = require("agent-harbor.test")
local task_id = __TASK_ID__
local state = nil
local reached = vim.wait(15000, function()
  panel.refresh()
  pcall(panel.select_task, task_id)
  state = test.side_panel_state()
  return state.daemon.state == "connected"
    and state.selectedTaskId == task_id
    and state.focusedTask
    and type(state.focusedTask.branchId) == "string"
    and state.focusedTask.branchId ~= ""
end, 100)
if not reached then
  error("timed out waiting for shareable Neovim task: " .. vim.json.encode(state or {}))
end

local panel_win = vim.fn.bufwinnr("Agent Harbor")
if panel_win ~= -1 then
  vim.cmd(panel_win .. "wincmd w")
end
vim.fn.cursor(1, 1)
if vim.fn.search("Actions: \\[Share Task\\]", "W") == 0 then
  error("Share Task row action was not rendered: " .. vim.json.encode(test.side_panel_state()))
end
panel.select_task_at_cursor()
state = test.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode({ state = state, lastShare = state.lastShare, unnamedRegister = vim.fn.getreg('"') }))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#
    .replace("__TASK_ID__", &serde_json::to_string(&task.task_id)?);
    let shared = run_neovim_json(&source, &lua, "neovim-share-task.lua").await?;

    let last_share = &shared["lastShare"];
    let share_url = last_share["url"].as_str().context("Neovim Share Task should produce a URL")?;
    let branch_id = last_share["branchId"]
        .as_str()
        .context("Neovim Share Task should record the branch id")?;
    assert!(
        share_url.starts_with("agent-harbor://fs/branch/"),
        "Neovim share URL should be an AgentHarborFS branch URL: {shared}"
    );
    assert!(
        share_url.contains("token="),
        "Neovim share URL should include a scoped token: {shared}"
    );
    assert_eq!(
        last_share["branchId"].as_str(),
        Some(task.branch_id.as_str()),
        "Neovim Share Task should scope the row's branch: {shared}"
    );
    assert_eq!(
        shared["unnamedRegister"].as_str(),
        Some(share_url),
        "Neovim Share Task should copy the URL to the unnamed register: {shared}"
    );

    let imported = post_json(
        receiver.daemon_base_url(),
        "/api/v1/agentharborfs/imports",
        json!({ "url": share_url }),
    )
    .await?;
    let imported_branch = imported["branchId"].as_str().context("import should return branchId")?;
    let source_hash =
        branch_file_hash(source.daemon_base_url(), branch_id, "imports/remote.txt").await?;
    let imported_hash = branch_file_hash(
        receiver.daemon_base_url(),
        imported_branch,
        "imports/remote.txt",
    )
    .await?;
    assert_eq!(
        imported_hash, source_hash,
        "second daemon import should preserve the shared file hash: imported={imported}"
    );
    let mount_path = imported["mountPath"].as_str().context("import should return mountPath")?;
    assert_eq!(
        std::fs::read_to_string(Path::new(mount_path).join("imports/remote.txt"))?,
        SHARED_CONTENT,
        "second daemon should materialize the shared snapshot content"
    );

    receiver.shutdown().await?;
    source.shutdown().await?;
    Ok(())
}

struct ShareableTask {
    task_id: String,
    branch_id: String,
}

async fn create_shareable_task(harness: &ScenarioHarness) -> Result<ShareableTask> {
    let workspace = prepare_source_workspace()?;
    let task = post_json(
        harness.daemon_base_url(),
        "/api/v1/tasks",
        json!({
            "prompt": "M45 Neovim share task row",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
            "workspace_path": workspace,
            "working_copy_mode": "in_place",
            "agents": [{
                "type": "acp",
                "model": "test-model",
                "count": 1,
                "acpStdioLaunchCommand": {
                    "binary": "true",
                    "args": []
                }
            }],
            "llmProvider": {
                "apiStyle": "anthropic",
                "baseUrl": harness.llm_mock_base_url(),
                "apiKey": "test-key-manager_agent",
                "model": "test-model"
            },
            "taskExecutor": { "engine": "agent-harbor" },
            "labels": {
                "agentHarborTaskTitle": "M45 Neovim share task",
                "agentHarbor.taskTitle": "M45 Neovim share task"
            }
        }),
    )
    .await?;
    let task_id = task["task_id"]
        .as_str()
        .context("task response should include task_id")?
        .to_string();
    let session_id = task["session_ids"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .context("task response should include first session id")?;
    let snapshot = post_json(
        harness.daemon_base_url(),
        "/api/v1/snapshots",
        json!({
            "workspacePath": workspace,
            "sessionId": session_id,
            "name": "m45-neovim-share-source",
        }),
    )
    .await?;
    let branch = post_json(
        harness.daemon_base_url(),
        "/api/v1/branches",
        json!({
            "fromSnapshot": snapshot["id"],
            "sessionId": session_id,
            "name": "m45-neovim-share-branch",
        }),
    )
    .await?;
    let branch_id = branch["id"].as_str().context("branch response should include id")?.to_string();
    Ok(ShareableTask { task_id, branch_id })
}

fn prepare_source_workspace() -> Result<String> {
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
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let workspace = PathBuf::from(runtime_dir)
        .join("ah3")
        .join(format!("m45-neovim-share-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(workspace.join("imports"))
        .with_context(|| format!("creating {}", workspace.display()))?;
    std::fs::write(workspace.join("imports").join("remote.txt"), SHARED_CONTENT)?;
    Ok(workspace.to_string_lossy().into_owned())
}

async fn branch_file_hash(base_url: &str, branch_id: &str, path: &str) -> Result<String> {
    let manifest = get_json(
        base_url,
        &format!(
            "/api/v1/agentharborfs/branches/{}/manifest",
            url_escape(branch_id)
        ),
    )
    .await?;
    manifest["entries"]
        .as_array()
        .context("manifest entries should be an array")?
        .iter()
        .find(|entry| entry["path"].as_str() == Some(path))
        .and_then(|entry| entry["hash"].as_str())
        .map(ToOwned::to_owned)
        .with_context(|| format!("manifest should include hash for {path}"))
}

async fn post_json(base_url: &str, path: &str, body: Value) -> Result<Value> {
    let response = http_client()?
        .post(format!("{base_url}{path}"))
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    decode_json_response(response).await
}

async fn get_json(base_url: &str, path: &str) -> Result<Value> {
    let response = http_client()?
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

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
}

async fn run_neovim_json(
    harness: &ScenarioHarness,
    lua_source: &str,
    script_name: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let script = harness.evidence_dir().join(script_name);
    let log = harness.evidence_dir().join(format!("{script_name}.log"));
    let stdout_path = harness.evidence_dir().join(format!("{script_name}.stdout"));
    let stderr_path = harness.evidence_dir().join(format!("{script_name}.stderr"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )
    .with_context(|| format!("writing Neovim script {}", script.display()))?;

    let stdout_file = std::fs::File::create(&stdout_path)
        .with_context(|| format!("creating Neovim stdout log {}", stdout_path.display()))?;
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("creating Neovim stderr log {}", stderr_path.display()))?;

    let mut command = Command::new("nvim");
    command
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawning Neovim headless harness")?;

    let status = match tokio::time::timeout(NEOVIM_HARNESS_TIMEOUT, child.wait()).await {
        Ok(result) => result.context("waiting for Neovim headless harness")?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            write_neovim_log(
                &log,
                &format!("timed out after {:?}", NEOVIM_HARNESS_TIMEOUT),
                &script,
                &stdout,
                &stderr,
            )?;
            bail!(
                "Neovim timed out after {:?}; killed process; log: {} ({} bytes){}{}",
                NEOVIM_HARNESS_TIMEOUT,
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0),
                ide_e2e_harness::editor_output_excerpt("Neovim stderr", &stderr),
                ide_e2e_harness::editor_output_excerpt("Neovim stdout", &stdout)
            );
        }
    };

    let stdout = std::fs::read_to_string(&stdout_path)
        .with_context(|| format!("reading Neovim stdout log {}", stdout_path.display()))?;
    let stderr = std::fs::read_to_string(&stderr_path)
        .with_context(|| format!("reading Neovim stderr log {}", stderr_path.display()))?;
    write_neovim_log(&log, &status.to_string(), &script, &stdout, &stderr)?;

    if !status.success() {
        bail!(
            "Neovim exited with status {}; log: {} ({} bytes)",
            status,
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}")).with_context(|| {
        format!(
            "extracting marked JSON from Neovim output; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    })
}

fn write_neovim_log(
    log: &Path,
    status: &str,
    script: &Path,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    std::fs::write(
        log,
        format!(
            "status: {}\nscript: {}\nstdout:\n{}\nstderr:\n{}",
            status,
            script.display(),
            stdout,
            stderr
        ),
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let payload_and_tail = &normalized[start..];
    let end = payload_and_tail
        .find(JSON_END)
        .or_else(|| payload_and_tail.rfind(JSON_END_TOKEN))
        .context("missing AH_JSON_END marker")?;
    serde_json::from_str(payload_and_tail[..end].trim()).context("parsing Neovim JSON payload")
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

#[test]
fn extract_marked_json_accepts_adjacent_end_marker() {
    let value = extract_marked_json("AH_JSON_BEGIN\n{\"ok\":true}AH_JSON_END\n").unwrap();
    assert_eq!(value, json!({ "ok": true }));
}

#[test]
fn extract_marked_json_uses_last_end_marker() {
    let value =
        extract_marked_json("AH_JSON_BEGIN\n{\"message\":\"AH_JSON_END is content\"}AH_JSON_END\n")
            .unwrap();
    assert_eq!(value, json!({ "message": "AH_JSON_END is content" }));
}
