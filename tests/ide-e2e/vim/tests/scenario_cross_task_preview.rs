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
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const FOCUSED_PROMPT: &str = "You are an Implementation Agent. Write the focused task README.";
const SOURCE_PROMPT: &str =
    "You are a Review Agent. Preview agentharborfs://branches/branch-preview-task/config.txt.";
const FOCUSED_ASSERTION_ID: &str = "ide-task-preview-focused";
const SOURCE_ASSERTION_ID: &str = "ide-task-preview-source";
const PREVIEW_BRANCH_NAME: &str = "branch-preview-task";
const PREVIEW_PATH: &str = "config.txt";
const PREVIEW_CONTENT: &str = "preview-only config=42\n";
const FOCUSED_CONTENT: &str = "focused workspace config=wrong\n";
const EXPECTED_SHA256: &str = "628fb0dd740172d96b05aba3badfdf3eed5f15234a89d0f644856263e5addd75";
// The panel must stay open long enough to absorb the asynchronous sub-agent
// fan-out that promotes the cross-task preview card into the focused task's
// timeline, then observe that card hold steady before we drive the preview.
// first appearance; 90s gives comfortable head-room under full-workspace load
// while staying well inside the nextest `host-interactive-e2e` slow-timeout.
const PANEL_TIMEOUT_MS: u64 = 90_000;
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_neovim_cross_task_preview() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness = ScenarioHarness::start(scenario_path("cross-task-preview.yaml")).await?;
    harness.health_check().await?;

    let focused = post_task(
        &harness,
        "m23-neovim-focused",
        FOCUSED_PROMPT,
        FOCUSED_ASSERTION_ID,
        "Focused implementation",
    )
    .await?;
    let source = post_task(
        &harness,
        "m23-neovim-source",
        SOURCE_PROMPT,
        SOURCE_ASSERTION_ID,
        "Preview source",
    )
    .await?;

    std::fs::write(focused.workspace_path.join(PREVIEW_PATH), FOCUSED_CONTENT)?;
    std::fs::write(source.workspace_path.join(PREVIEW_PATH), "")?;
    let base = create_snapshot(
        &harness,
        &source.workspace_path,
        &source.session_id,
        None,
        "m23-neovim-base",
    )
    .await?;
    let branch = create_branch(&harness, &base, &source.session_id, PREVIEW_BRANCH_NAME).await?;
    std::fs::write(source.workspace_path.join(PREVIEW_PATH), PREVIEW_CONTENT)?;
    create_snapshot(
        &harness,
        &source.workspace_path,
        &source.session_id,
        Some(&branch.id),
        "m23-neovim-head",
    )
    .await?;

    let requested_uri = format!("agentharborfs://{}/{PREVIEW_PATH}", branch.id);
    let daemon_bytes = read_branch_file(&harness, &branch.id, PREVIEW_PATH).await?;
    assert_eq!(sha256_hex(&daemon_bytes), EXPECTED_SHA256);
    wait_for_task_history_text(
        &harness,
        &source.task_id,
        &[PREVIEW_PATH, "without switching the focused task"],
    )
    .await?;

    for mode in ["preview", "switch", "new-tab"] {
        let state = run_neovim_json(
            &harness,
            &format!(
                r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 100,
    probe_timeout_ms = 5000,
    auto_start = false,
  }},
	  panel = {{
	    refresh_interval_ms = 100,
	    history_limit = 200,
	    mode = "split",
	  }},
	  cross_task_files = "preview",
	}})

vim.cmd("AgentHarbor")
local panel = require("agent-harbor.panel")
local test = require("agent-harbor.test")
local focused_task = {focused_json}
local preview_uri = {uri_json}
panel.select_task(focused_task)
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()

local state = nil
local card = nil
local next_refresh_ms = 0
-- Wait not just for the first frame where the cross-task preview card appears,
-- but until the focused task's timeline has *settled*: the preview card is
-- promoted into the focused task's history by asynchronous sub-agent fan-out,
-- and under full-workspace load the timeline keeps gaining cards for several
-- hundred milliseconds after the preview card first lands. Breaking on the
-- first appearance captures a still-growing timeline whose card list (and the
-- previewUri-bearing card we drive next) can be reshuffled by the next refresh.
-- Require the timeline event count to hold steady with the card present across
-- several consecutive polls before driving the preview.
local last_count = -1
local stable = 0
local reached = vim.wait({timeout_ms}, function()
  local now = vim.uv.now()
  if now >= next_refresh_ms then
    panel.refresh()
    next_refresh_ms = now + 500
  end
  state = test.side_panel_state()
  card = nil
  for _, candidate in ipairs(state.timelineCards or {{}}) do
    if candidate.previewUri == preview_uri then
      card = candidate
      break
    end
  end
  local ready = state.daemon.state == "connected"
    and state.selectedTaskId == focused_task
    and card ~= nil
  if not ready then
    stable = 0
    return false
  end
  local count = state.timelineEventCount or 0
  if count == last_count then
    stable = stable + 1
  else
    stable = 0
  end
  last_count = count
  return stable >= 5
end, 100)
if not reached then
  error("timed out waiting for cross-task preview card: " .. vim.json.encode(state or {{}}))
end

	local mode = {mode_json}
	local before = test.side_panel_state()
	local tab_count_before = vim.fn.tabpagenr("$")
	local warmup_preview = nil
	local warmup_after = nil
	if mode ~= "preview" then
	  panel.open_card_preview(card)
	  warmup_preview = test.cross_task_preview_state()
	  warmup_after = test.side_panel_state()
	  require("agent-harbor.config").get().cross_task_files = mode
	  tab_count_before = vim.fn.tabpagenr("$")
	end
	panel.open_card_preview(card)
	local preview = test.cross_task_preview_state()
	local after = test.side_panel_state()
	print("AH_JSON_BEGIN")
	print(vim.json.encode({{ before = before, preview = preview, after = after, tabCountBefore = tab_count_before, warmupPreview = warmup_preview, warmupAfter = warmup_after }}))
	print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
                mode_json = serde_json::to_string(mode)?,
                focused_json = serde_json::to_string(&focused.task_id)?,
                uri_json = serde_json::to_string(&requested_uri)?,
                timeout_ms = PANEL_TIMEOUT_MS,
            ),
            &format!("neovim-cross-task-{mode}.lua"),
        )
        .await
        .with_context(|| format!("running Neovim cross-task mode {mode}"))?;
        assert_neovim_mode_state(mode, &state, &focused, &source, &branch, &daemon_bytes)?;
    }

    let rejected = run_neovim_json(
        &harness,
        r#"
local ok, err = pcall(function()
  require("agent-harbor").setup({ cross_task_files = "new-frame" })
end)
print("AH_JSON_BEGIN")
print(vim.json.encode({ ok = ok, err = tostring(err) }))
print("AH_JSON_END")
os.exit(0)
"#,
        "neovim-cross-task-new-frame-rejected.lua",
    )
    .await?;
    assert_eq!(
        rejected["ok"], false,
        "Neovim must reject unsupported new-frame mode: {rejected}"
    );
    assert!(
        rejected["err"].as_str().unwrap_or_default().contains("new-frame"),
        "rejection should name unsupported new-frame mode: {rejected}"
    );

    harness.shutdown().await?;
    Ok(())
}

fn assert_neovim_mode_state(
    mode: &str,
    state: &Value,
    focused: &PostedTask,
    source: &PostedTask,
    branch: &CreatedBranch,
    daemon_bytes: &[u8],
) -> Result<()> {
    let opened = &state["preview"];
    if mode != "preview" {
        assert_neovim_warmup_preview_state(mode, state, focused, branch)?;
    }
    assert_eq!(
        state["before"]["selectedTaskId"].as_str(),
        Some(focused.task_id.as_str()),
        "precondition should focus the focused task for {mode}: {state}"
    );
    assert_eq!(
        opened["name"].as_str(),
        Some(source.workspace_path.join(PREVIEW_PATH).to_string_lossy().as_ref()),
        "{mode} should visit the foreign branch path: {state}"
    );
    assert_eq!(
        opened["content"].as_str(),
        Some(PREVIEW_CONTENT),
        "{mode} content: {state}"
    );
    assert_ne!(
        opened["content"].as_str(),
        Some(FOCUSED_CONTENT),
        "{mode} must not read from the focused live workspace: {state}"
    );
    assert_eq!(
        sha256_hex(opened["content"].as_str().unwrap_or_default().as_bytes()),
        sha256_hex(daemon_bytes),
        "{mode} bytes should match daemon branch-file bytes: {state}"
    );
    assert_eq!(
        sha256_hex(opened["content"].as_str().unwrap_or_default().as_bytes()),
        EXPECTED_SHA256
    );

    match mode {
        "preview" => {
            assert_eq!(
                state["after"]["selectedTaskId"].as_str(),
                Some(focused.task_id.as_str()),
                "preview must not switch focused task: {state}"
            );
            assert_eq!(
                opened["readOnly"], true,
                "preview buffer should be read-only: {state}"
            );
            assert_eq!(
                opened["modifiable"], false,
                "preview buffer should reject edits: {state}"
            );
            assert_eq!(
                opened["preview"], true,
                "preview metadata should be set: {state}"
            );
            assert_eq!(
                opened["branchId"].as_str(),
                Some(branch.id.as_str()),
                "preview should resolve the daemon branch id, not only the URI name: {state}"
            );
            assert_eq!(
                opened["path"].as_str(),
                Some(PREVIEW_PATH),
                "preview path: {state}"
            );
            assert_eq!(
                opened["cwd"].as_str(),
                Some(source.workspace_path.to_string_lossy().as_ref()),
                "preview cwd should be the foreign branch workspace: {state}"
            );
            assert!(
                opened["banner"].as_str().unwrap_or_default().contains("read-only")
                    && opened["banner"].as_str().unwrap_or_default().contains(&branch.id),
                "extmark/banner state should warn about the read-only AgentHarborFS preview: {state}"
            );
        }
        "switch" => {
            assert_eq!(
                state["after"]["selectedTaskId"].as_str(),
                Some(source.task_id.as_str()),
                "switch should focus the source task: {state}"
            );
            assert_eq!(
                opened["readOnly"], false,
                "switch should open a normal writable file buffer: {state}"
            );
            assert_eq!(
                opened["modifiable"], true,
                "switch should restore modifiable=true on a reused preview buffer: {state}"
            );
            assert_eq!(
                opened["preview"], false,
                "switch must not leave preview metadata on the opened file: {state}"
            );
            assert_preview_metadata_cleared(mode, opened, state);
            assert_eq!(
                opened["cwd"].as_str(),
                Some(source.workspace_path.to_string_lossy().as_ref()),
                "switch cwd should be source branch root: {state}"
            );
            assert_eq!(
                opened["workspace"]["branchId"].as_str(),
                Some(branch.id.as_str()),
                "switch should re-root workspace state to the source branch: {state}"
            );
        }
        "new-tab" => {
            assert_eq!(
                state["after"]["selectedTaskId"].as_str(),
                Some(focused.task_id.as_str()),
                "new-tab should not switch the side-panel focused task: {state}"
            );
            assert_eq!(
                opened["readOnly"], false,
                "new-tab should open a normal writable file buffer: {state}"
            );
            assert_eq!(
                opened["modifiable"], true,
                "new-tab should restore modifiable=true on a reused preview buffer: {state}"
            );
            assert_eq!(
                opened["preview"], false,
                "new-tab must not leave preview metadata on the opened file: {state}"
            );
            assert_preview_metadata_cleared(mode, opened, state);
            assert_eq!(
                opened["tabCount"].as_u64(),
                state["tabCountBefore"].as_u64().map(|count| count + 1),
                "new-tab should create exactly one tab: {state}"
            );
            assert_eq!(
                opened["tabCwd"].as_str(),
                Some(source.workspace_path.to_string_lossy().as_ref()),
                "new-tab should :tcd to the source branch root: {state}"
            );
        }
        other => bail!("unhandled Neovim cross-task mode {other}"),
    }
    Ok(())
}

fn assert_neovim_warmup_preview_state(
    mode: &str,
    state: &Value,
    focused: &PostedTask,
    branch: &CreatedBranch,
) -> Result<()> {
    let warmup = &state["warmupPreview"];
    assert_eq!(
        state["warmupAfter"]["selectedTaskId"].as_str(),
        Some(focused.task_id.as_str()),
        "{mode} warmup preview must preserve focused task selection: {state}"
    );
    assert_eq!(
        warmup["readOnly"], true,
        "{mode} warmup must first open a read-only preview buffer in the same Neovim process: {state}"
    );
    assert_eq!(
        warmup["modifiable"], false,
        "{mode} warmup preview should be non-modifiable before normal open: {state}"
    );
    assert_eq!(
        warmup["preview"], true,
        "{mode} warmup preview metadata should be set before normal open: {state}"
    );
    assert_eq!(
        warmup["branchId"].as_str(),
        Some(branch.id.as_str()),
        "{mode} warmup preview should resolve the source branch id: {state}"
    );
    assert!(
        warmup["banner"].as_str().unwrap_or_default().contains("AgentHarborFS preview"),
        "{mode} warmup preview should install the preview banner/extmark: {state}"
    );
    assert_eq!(
        warmup["buffer"].as_u64(),
        state["preview"]["buffer"].as_u64(),
        "{mode} should reopen and normalize the same Neovim buffer after preview warmup: {state}"
    );
    Ok(())
}

fn assert_preview_metadata_cleared(mode: &str, opened: &Value, state: &Value) {
    assert!(
        opened["banner"].as_str().is_none(),
        "{mode} must clear stale preview banner metadata: {state}"
    );
    assert!(
        opened["branchId"].as_str().is_none(),
        "{mode} must clear stale preview branch metadata: {state}"
    );
    assert!(
        opened["path"].as_str().is_none(),
        "{mode} must clear stale preview path metadata: {state}"
    );
    assert!(
        opened["root"].as_str().is_none(),
        "{mode} must clear stale preview root metadata: {state}"
    );
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    session_id: String,
    workspace_path: PathBuf,
}

#[derive(Debug)]
struct CreatedBranch {
    id: String,
}

async fn post_task(
    harness: &ScenarioHarness,
    evidence_name: &str,
    prompt: &str,
    assertion_id: &str,
    title: &str,
) -> Result<PostedTask> {
    let repo = repo_root()?;
    let workspace_path = prepare_workspace(evidence_name)?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let evidence_dir = harness.evidence_dir().join(evidence_name);
    std::fs::create_dir_all(&evidence_dir)?;
    let body = json!({
        "prompt": prompt,
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace_path.clone(),
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "acpStdioLaunchCommand": {
                "binary": mock_agent,
                "args": [
                    "--scenario", harness.scenario_path(),
                    "--disable-follower",
                    "--grace-period-ms", "0",
                    "--log-file", evidence_dir.join("mock-agent.log"),
                    "--log-level", "debug"
                ]
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "labels": {
            "agentHarborTaskId": assertion_id,
            "agentHarborTaskTitle": title,
            "agentHarbor.taskId": assertion_id,
            "agentHarbor.taskTitle": title,
            "agentHarborBranchId": if assertion_id == SOURCE_ASSERTION_ID { PREVIEW_BRANCH_NAME } else { "branch-preview-focused" },
            "agentHarbor.branchId": if assertion_id == SOURCE_ASSERTION_ID { PREVIEW_BRANCH_NAME } else { "branch-preview-focused" }
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    Ok(PostedTask {
        task_id: value["task_id"].as_str().context("task_id missing")?.to_owned(),
        session_id: value["session_ids"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .context("session_ids[0] missing")?
            .to_owned(),
        workspace_path,
    })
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
    value["id"].as_str().map(ToOwned::to_owned).context("snapshot id missing")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<CreatedBranch> {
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
    Ok(CreatedBranch {
        id: value["id"].as_str().context("branch id missing")?.to_owned(),
    })
}

async fn read_branch_file(
    harness: &ScenarioHarness,
    branch_id: &str,
    path: &str,
) -> Result<Vec<u8>> {
    let client = http_client()?;
    let response = client
        .get(format!(
            "{}/api/v1/branches/{branch_id}/files/{path}",
            harness.daemon_base_url()
        ))
        .send()
        .await
        .context("GET branch file")?;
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

async fn wait_for_task_history_text(
    harness: &ScenarioHarness,
    task_id: &str,
    required_snippets: &[&str],
) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let text = read_task_history_text(harness, task_id).await?;
        if required_snippets.iter().all(|snippet| text.contains(snippet)) {
            return Ok(text);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for task history snippets {required_snippets:?}; last={text}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn read_task_history_text(harness: &ScenarioHarness, task_id: &str) -> Result<String> {
    let sessions = get_json(harness, &format!("/api/v1/tasks/{task_id}/sessions")).await?;
    let mut text = serde_json::to_string(&sessions)?;
    let session_items = sessions["sessions"].as_array().cloned().unwrap_or_default();
    for session in session_items {
        if let Some(session_id) = session["id"].as_str() {
            let history = get_json(
                harness,
                &format!("/api/v1/sessions/{session_id}/events/history?limit=300"),
            )
            .await?;
            text.push('\n');
            text.push_str(&serde_json::to_string(&history)?);
        }
    }
    Ok(text)
}

async fn get_json(harness: &ScenarioHarness, path: &str) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .get(format!("{}{}", harness.daemon_base_url(), path))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("GET {path} failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing JSON: {text}"))
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("POST {path} failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing JSON: {text}"))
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
    let tmp_dir = harness.evidence_dir().join(format!("{script_name}.tmp"));
    std::fs::create_dir_all(&tmp_dir)?;
    let script = harness.evidence_dir().join(script_name);
    let log = harness.evidence_dir().join(script_name.replace(".lua", ".log"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )?;
    let output = Command::new("nvim")
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Neovim headless harness")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    std::fs::write(
        &log,
        format!(
            "status: {}\nscript: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            script.display(),
            stdout,
            stderr
        ),
    )?;
    if !output.status.success() {
        bail!(
            "Neovim exited with status {}; log: {} ({} bytes)",
            output.status,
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

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..]
        .find(JSON_END)
        .or_else(|| normalized[start..].find("AH_JSON_END"))
        .context("missing AH_JSON_END marker")?
        + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn prepare_workspace(name: &str) -> Result<PathBuf> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(16).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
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
    let root = PathBuf::from(runtime_dir).join("ah3").join("m23-neovim").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    std::fs::create_dir_all(&root)?;
    Ok(root)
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
    std::fs::create_dir_all(&socket_dir)?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn resolve_workspace_binary(
    repo: &Path,
    package: &str,
    binary: &str,
    env_var: &str,
) -> Result<PathBuf> {
    if let Ok(path) = std::env::var(env_var) {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
    }
    let direct = repo
        .join("target")
        .join("debug")
        .join(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
    if direct.exists() {
        return Ok(direct);
    }
    let status = std::process::Command::new("cargo")
        .arg("build")
        .arg("-p")
        .arg(package)
        .arg("--bin")
        .arg(binary)
        .current_dir(repo)
        .status()
        .context("building workspace binary")?;
    if !status.success() {
        bail!("cargo build -p {package} --bin {binary} failed with {status}");
    }
    Ok(direct)
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}
