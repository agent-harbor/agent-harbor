// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The daemon-backed scenario test below requires `ah daemon serve`, which is
// currently Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on
// `#[cfg(unix)]`); only that test is gated so the pure parsing unit tests in
// this file still run on Windows.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::path::{Path, PathBuf};
use std::process::Stdio as StdStdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::{ScenarioHarness, resolve_or_build_workspace_binary};
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const JSON_END_TOKEN: &str = "AH_JSON_END";
const PROMPT: &str = "Editor M2 manager kickoff: delayed feedback request";
const TITLE: &str = "Delayed feedback approval";
const ASSERTION_ID: &str = "ide-task-feedback-delayed";
const RESPONSE_TEXT: &str = "Approved after checking the diff from Neovim";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[cfg(unix)]
#[tokio::test]
async fn scenario_neovim_feedback_delayed() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("feedback-request-delayed-response.yaml")).await?;
    harness.health_check().await?;

    let posted = post_feedback_task(&harness, "neovim-m15-feedback-delayed").await?;
    let session_id = wait_for_supervisor_session(&harness, &posted.task_id).await?;
    let feedback = create_feedback_request(
        &harness,
        &posted.task_id,
        &session_id,
        "question",
        "Approve after checking the diff?",
    )
    .await?;
    let feedback_id = feedback["id"].as_str().context("feedback id")?;
    write_feedback_gate_config(
        &posted.workspace_path,
        "delayed-response-gate",
        &harness,
        &posted.task_id,
        feedback_id,
        RESPONSE_TEXT,
        60_000,
    )?;

    let pending = run_neovim_json(
        &harness,
        &format!(
            r#"
{setup}
vim.cmd("AgentHarbor")
local panel = require("agent-harbor.panel")
panel.select_task({task_id_json})
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
local state = nil
local reached = vim.wait(15000, function()
  panel.refresh()
  state = require("agent-harbor.test").side_panel_state()
  local banner = state.feedbackBanner or {{}}
  local pending_task = false
  for _, id in ipairs(state.pendingFeedbackTaskIds or {{}}) do
    if id == {task_id_json} then pending_task = true end
  end
  return pending_task
    and banner.feedbackId == {feedback_id_json}
    and tostring(banner.question or ""):find("Approve after checking", 1, true)
    and state.replyOverlay
    and state.replyOverlay.visible == true
end, 150)
if not reached then error("timed out waiting for delayed pending feedback: " .. vim.json.encode(state or {{}})) end
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
            setup = neovim_setup(),
            task_id_json = serde_json::to_string(&posted.task_id)?,
            feedback_id_json = serde_json::to_string(feedback_id)?,
        ),
        "neovim-feedback-delayed-pending.lua",
    )
    .await?;
    assert_eq!(
        pending["feedbackBanner"]["feedbackId"], feedback["id"],
        "Neovim should render pending feedback before the delayed answer: {pending}"
    );
    assert_ne!(
        pending["focusedStatus"].as_str(),
        Some("completed"),
        "task should not be completed while feedback is pending: {pending}"
    );
    assert!(
        pending["replyOverlay"]["visible"].as_bool() == Some(true),
        "reply overlay should persist for pending feedback: {pending}"
    );

    tokio::time::sleep(Duration::from_millis(5_250)).await;
    let still_pending = get_feedback(&harness, &posted.task_id, feedback_id).await?;
    assert_eq!(
        still_pending["status"], "pending",
        "supervisor should not advance before the Neovim response: {still_pending}"
    );
    let history_before = read_history_text(&harness, &posted.task_id).await?;
    assert!(
        !history_before.contains(RESPONSE_TEXT)
            && !history_before.contains("m7-feedback-gate answered"),
        "history should not contain the late response before Neovim submits it: {history_before}"
    );

    let neovim = run_neovim_json(
        &harness,
        &format!(
            r#"
{setup}
vim.cmd("AgentHarbor")
local panel = require("agent-harbor.panel")
panel.select_task({task_id_json})
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
local test = require("agent-harbor.test")
local pending = nil
local reached = vim.wait(25000, function()
  panel.refresh()
  pending = test.side_panel_state()
  local banner = pending.feedbackBanner or {{}}
  return banner.feedbackId == {feedback_id_json}
    and tostring(banner.question or ""):find("Approve after checking", 1, true)
end, 150)
if not reached then error("timed out waiting for popup feedback target: " .. vim.json.encode(pending or {{}})) end
vim.cmd("AgentHarborReply!")
local popup = require("agent-harbor.reply").state.popup_bufnr
vim.api.nvim_buf_set_lines(popup, 0, -1, false, vim.split({response_json}, "\n", {{ plain = true }}))
vim.api.nvim_set_current_buf(popup)
require("agent-harbor.reply").popup_submit()
local after = nil
reached = vim.wait(25000, function()
  panel.refresh()
  after = test.side_panel_state()
  return after.selectedTaskId == {task_id_json}
    and after.focusedStatus == "completed"
end, 150)
if not reached then error("timed out after delayed popup submit: " .. vim.json.encode(after or {{}})) end
print("AH_JSON_BEGIN")
print(vim.json.encode({{ pending = pending, after = after }}))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
            setup = neovim_setup(),
            task_id_json = serde_json::to_string(&posted.task_id)?,
            feedback_id_json = serde_json::to_string(feedback_id)?,
            response_json = serde_json::to_string(RESPONSE_TEXT)?,
        ),
        "neovim-feedback-delayed-reply.lua",
    )
    .await?;
    assert_eq!(
        neovim["pending"]["feedbackBanner"]["feedbackId"], feedback["id"],
        "popup submit should start from the pending Neovim feedback UI: {neovim}"
    );
    assert_eq!(
        neovim["after"]["focusedStatus"], "completed",
        "task should complete after the delayed Neovim popup response: {neovim}"
    );

    let feedback_after = get_feedback(&harness, &posted.task_id, feedback_id).await?;
    assert_eq!(
        feedback_after["status"], "answered",
        "feedback state: {feedback_after}"
    );
    assert!(
        serde_json::to_string(&feedback_after)?.contains(RESPONSE_TEXT),
        "stored feedback response should include editor text: {feedback_after}"
    );
    let history = wait_for_history_text(&harness, &posted.task_id, RESPONSE_TEXT).await?;
    assert!(
        history.contains("feedback_responded")
            && history.contains("Supervisor received the delayed editor response")
            && history.contains(RESPONSE_TEXT),
        "daemon history should prove the late response reached the supervisor: {history}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    workspace_path: String,
}

async fn post_feedback_task(harness: &ScenarioHarness, evidence_name: &str) -> Result<PostedTask> {
    let _repo = repo_root()?;
    let workspace = prepare_workspace(evidence_name)?;
    install_feedback_gate_script(&workspace)?;
    let mock_agent = resolve_or_build_workspace_binary("mock-agent")?;
    let evidence_dir = harness.evidence_dir().join(evidence_name);
    std::fs::create_dir_all(&evidence_dir)
        .with_context(|| format!("creating {}", evidence_dir.display()))?;

    let body = json!({
        "prompt": PROMPT,
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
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
        "taskExecutor": { "engine": "agent-harbor" },
        "labels": {
            "agentHarborTaskId": ASSERTION_ID,
            "agentHarborTaskTitle": TITLE,
            "agentHarbor.taskId": ASSERTION_ID,
            "agentHarbor.taskTitle": TITLE
        }
    });

    let response = http_client()?
        .post(format!("{}/api/v1/tasks", harness.daemon_base_url()))
        .json(&body)
        .send()
        .await
        .context("posting feedback task")?;
    let status = response.status();
    let text = response.text().await.context("reading task response")?;
    if !status.is_success() {
        bail!("POST /api/v1/tasks failed with {status}: {text}");
    }
    let value: Value = serde_json::from_str(&text).context("parsing task response")?;
    Ok(PostedTask {
        task_id: value["task_id"].as_str().context("task_id")?.to_owned(),
        workspace_path: workspace,
    })
}

async fn create_feedback_request(
    harness: &ScenarioHarness,
    task_id: &str,
    session_id: &str,
    feedback_type: &str,
    question: &str,
) -> Result<Value> {
    let created: Value = http_client()?
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            harness.daemon_base_url()
        ))
        .json(&json!({ "type": feedback_type, "question": question, "sessionId": session_id }))
        .send()
        .await
        .context("creating feedback request")?
        .error_for_status()
        .context("feedback create status")?
        .json()
        .await
        .context("parsing feedback create response")?;
    get_feedback(
        harness,
        task_id,
        created["id"].as_str().context("created feedback id")?,
    )
    .await
}

/// Wait for the running supervisor sub-session of TASK_ID and return its id.
///
/// This is the session that opens the delayed request and then blocks on it,
/// so it is the one the answer has to reach. The first session the task lists
/// is the task's own parent, which for an `engine: agent-harbor` task runs the
/// loop driver: it registers no structured-prompt consumer and owns no
/// recorder, so `POST .../feedback/<id>/respond` against it fails both
/// delivery routes with 409 and the request stays pending for ever. A
/// `queued` phase session is no better — it has produced nothing and may never
/// run. The sibling immediate-feedback tests already avoid both by taking the
/// session the editor has selected.
async fn wait_for_supervisor_session(harness: &ScenarioHarness, task_id: &str) -> Result<String> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let sessions: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}/sessions",
                harness.daemon_base_url()
            ))
            .send()
            .await
            .context("requesting task sessions")?
            .error_for_status()
            .context("task sessions status")?
            .json()
            .await
            .context("parsing task sessions")?;
        let listed = sessions["sessions"].as_array().cloned().unwrap_or_default();
        let supervisor = listed.iter().find_map(|session| {
            if session["role"].as_str() != Some("supervisor")
                || session["status"].as_str() == Some("queued")
            {
                return None;
            }
            session["id"].as_str().map(ToOwned::to_owned)
        });
        if let Some(session_id) = supervisor {
            return Ok(session_id);
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for the running supervisor session of task {task_id}; \
                 listed={:?}",
                listed
                    .iter()
                    .map(|session| (
                        session["id"].as_str(),
                        session["role"].as_str(),
                        session["status"].as_str()
                    ))
                    .collect::<Vec<_>>()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn get_feedback(
    harness: &ScenarioHarness,
    task_id: &str,
    feedback_id: &str,
) -> Result<Value> {
    http_client()?
        .get(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}",
            harness.daemon_base_url()
        ))
        .send()
        .await
        .context("getting feedback")?
        .error_for_status()
        .context("feedback get status")?
        .json()
        .await
        .context("parsing feedback")
}

async fn wait_for_history_text(
    harness: &ScenarioHarness,
    task_id: &str,
    expected: &str,
) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let decoded_text = read_history_text(harness, task_id).await?;
        if decoded_text.contains(expected)
            && decoded_text.contains("feedback_responded")
            && decoded_text.contains("Supervisor received the delayed editor response")
        {
            return Ok(decoded_text);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for feedback history; last={decoded_text}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn read_history_text(harness: &ScenarioHarness, task_id: &str) -> Result<String> {
    let client = http_client()?;
    let sessions: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}/sessions",
            harness.daemon_base_url()
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut parts = Vec::new();
    for session in sessions["sessions"].as_array().into_iter().flatten() {
        let Some(session_id) = session["id"].as_str() else {
            continue;
        };
        let history: Value = client
            .get(format!(
                "{}/api/v1/sessions/{session_id}/events/history?limit=200",
                harness.daemon_base_url()
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        collect_decoded_text(&history, &mut parts);
    }
    Ok(parts.join("\n"))
}

fn collect_decoded_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.to_owned()),
        Value::Array(items) => {
            if let Some(text) = bytes_to_string(items) {
                out.push(text);
            } else {
                for item in items {
                    collect_decoded_text(item, out);
                }
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                collect_decoded_text(value, out);
            }
        }
        _ => {}
    }
}

fn bytes_to_string(items: &[Value]) -> Option<String> {
    let mut bytes = Vec::with_capacity(items.len());
    for item in items {
        let byte = item.as_u64()?;
        if byte > u8::MAX.into() {
            return None;
        }
        bytes.push(byte as u8);
    }
    String::from_utf8(bytes).ok()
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
        .stdout(StdStdio::piped())
        .stderr(StdStdio::piped())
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
            "Neovim exited with status {}; log: {}",
            output.status,
            log.display()
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}")).with_context(|| {
        format!(
            "extracting marked JSON from Neovim output; log: {}",
            log.display()
        )
    })
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let payload = &normalized[start..];
    if let Some(end) = payload.find(JSON_END) {
        return parse_neovim_json_payload(&payload[..end]);
    }
    for (end, _) in payload.match_indices(JSON_END_TOKEN) {
        if let Ok(value) = serde_json::from_str(&payload[..end]) {
            return Ok(value);
        }
    }
    if payload.contains(JSON_END_TOKEN) {
        bail!("bare AH_JSON_END marker was present, but no preceding complete JSON payload parsed");
    }
    bail!("missing AH_JSON_END marker")
}

fn parse_neovim_json_payload(payload: &str) -> Result<Value> {
    serde_json::from_str(payload).context("parsing Neovim JSON payload")
}

#[test]
fn extract_marked_json_accepts_standard_end_marker() -> Result<()> {
    let parsed = extract_marked_json(
        r#"ignored
AH_JSON_BEGIN
{"status":"completed","answer":true}
AH_JSON_END
after-marker diagnostics"#,
    )?;

    assert_eq!(parsed, json!({"status": "completed", "answer": true}));
    Ok(())
}

#[test]
fn extract_marked_json_accepts_bare_end_marker_after_complete_payload() -> Result<()> {
    let parsed = extract_marked_json(
        r#"AH_JSON_BEGIN
{"status":"completed","answer":true}AH_JSON_END
after-marker diagnostics"#,
    )?;

    assert_eq!(parsed, json!({"status": "completed", "answer": true}));
    Ok(())
}

#[test]
fn extract_marked_json_does_not_stop_at_bare_marker_inside_json_string() -> Result<()> {
    let parsed = extract_marked_json(
        r#"AH_JSON_BEGIN
{"message":"AH_JSON_END is ordinary string content","answer":true}AH_JSON_END"#,
    )?;

    assert_eq!(
        parsed,
        json!({"message": "AH_JSON_END is ordinary string content", "answer": true})
    );
    Ok(())
}

#[test]
fn extract_marked_json_rejects_bare_marker_without_complete_payload() {
    let error = extract_marked_json(
        r#"AH_JSON_BEGIN
{"message":"unterminated AH_JSON_END"#,
    )
    .unwrap_err();

    assert!(
        error.to_string().contains("bare AH_JSON_END marker was present"),
        "unexpected error: {error:#}"
    );
}

fn prepare_workspace(name: &str) -> Result<String> {
    let suffix = format!(
        "nfd{}-{}-{}",
        std::process::id(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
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
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(format!("{name}-{suffix}"));
    // Integration-test binaries have independent counters and run
    // concurrently, and PIDs are reused across runs, so the timestamp is what
    // keeps one binary from reusing another run's directory. A reused
    // workspace still holds the previous run's `.status.org` with M1 marked
    // completed; the loop driver loads it, finds no incomplete milestone and
    // finishes with zero sessions, which silently skips the feedback round
    // trip this test exists to prove. Start from a pristine directory.
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(workspace.join("src"))?;
    std::fs::write(
        workspace.join("Cargo.toml"),
        "[package]\nname = \"editor-feedback-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    std::fs::write(
        workspace.join("src").join("lib.rs"),
        "pub fn greet(name: &str) -> String {\n    todo!(\"implement greeting\")\n}\n",
    )?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn install_feedback_gate_script(workspace: &str) -> Result<()> {
    let feedback_dir = Path::new(workspace).join(".ah").join("feedback");
    std::fs::create_dir_all(&feedback_dir)?;
    std::fs::write(
        feedback_dir.join("wait-for-feedback-answer.mjs"),
        r#"import fs from 'node:fs/promises';
const configPath = process.argv[2];
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const startedAt = Date.now();
let config;
while (Date.now() - startedAt < 9000) {
  try { config = JSON.parse(await fs.readFile(configPath, 'utf8')); break; }
  catch (error) { if (error && error.code !== 'ENOENT') throw error; await sleep(100); }
}
if (!config) throw new Error(`m7-feedback-gate timed out waiting for config ${configPath}`);
const timeoutMs = Number(config.timeoutMs ?? 9000);
const baseUrl = String(config.daemonBaseUrl).replace(/\/$/, '');
const url = `${baseUrl}/api/v1/tasks/${encodeURIComponent(String(config.taskId))}/feedback/${encodeURIComponent(String(config.feedbackId))}`;
while (Date.now() - startedAt < timeoutMs) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`m7-feedback-gate GET ${url} failed with HTTP ${response.status}: ${await response.text()}`);
  const item = await response.json();
  const itemJson = JSON.stringify(item);
  if (item.status === 'answered') {
    if (config.expectedText && !itemJson.includes(String(config.expectedText))) throw new Error(`m7-feedback-gate saw answered feedback without expected text ${JSON.stringify(config.expectedText)}: ${itemJson}`);
    console.log(`m7-feedback-gate answered ${config.feedbackId}: ${itemJson}`);
    process.exit(0);
  }
  await sleep(150);
}
throw new Error(`m7-feedback-gate timed out before feedback ${config.feedbackId} was answered`);
"#,
    )?;
    Ok(())
}

fn write_feedback_gate_config(
    workspace: &str,
    gate_name: &str,
    harness: &ScenarioHarness,
    task_id: &str,
    feedback_id: &str,
    expected_text: &str,
    timeout_ms: u64,
) -> Result<()> {
    let feedback_dir = Path::new(workspace).join(".ah").join("feedback");
    std::fs::create_dir_all(&feedback_dir)?;
    std::fs::write(
        feedback_dir.join(format!("{gate_name}.json")),
        serde_json::to_string_pretty(&json!({
            "daemonBaseUrl": harness.daemon_base_url(),
            "taskId": task_id,
            "feedbackId": feedback_id,
            "expectedText": expected_text,
            "timeoutMs": timeout_ms,
        }))?,
    )?;
    Ok(())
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

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
}

fn neovim_setup() -> &'static str {
    r#"local ah = require("agent-harbor")
ah.setup({
  daemon = { poll_interval_ms = 100, probe_timeout_ms = 5000, auto_start = false },
  panel = { refresh_interval_ms = 100, history_limit = 200, mode = "split" },
})"#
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
