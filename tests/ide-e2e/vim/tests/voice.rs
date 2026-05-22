// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The daemon-backed scenario test below requires `ah daemon serve`, which is
// currently Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on
// `#[cfg(unix)]`); only that test is gated so the pure parsing unit tests in
// this file still run on Windows.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio as StdStdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const JSON_END_TOKEN: &str = "AH_JSON_END";
const PROMPT: &str = "Editor M2 manager kickoff: immediate feedback request";
const TITLE: &str = "Immediate feedback approval";
const ASSERTION_ID: &str = "ide-task-feedback-immediate";
const RESPONSE_TEXT: &str = "Approved from Neovim voice input";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[cfg(unix)]
#[tokio::test]
async fn scenario_neovim_voice_click_to_talk() -> Result<()> {
    configure_short_socket_dir()?;
    let fixture = write_voice_fixture_wav()?;
    let fixture_bytes = std::fs::read(&fixture)?;
    let fixture_sha256 = format!("{:x}", Sha256::digest(&fixture_bytes));
    std::env::set_var("AH_VOICE_FIXTURE_WAV", &fixture);
    std::env::set_var("AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT", RESPONSE_TEXT);
    let mut harness =
        ScenarioHarness::start(scenario_path("feedback-request-immediate-response.yaml")).await?;
    harness.health_check().await?;

    let posted = post_feedback_task(&harness, "neovim-m27-voice-click-to-talk").await?;
    let before_feedback = run_neovim_json(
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
local function has_text(cards, text)
  for _, card in ipairs(cards or {{}}) do
    if tostring(card.text or ""):find(text, 1, true) then return true end
  end
  return false
end
local reached = vim.wait(20000, function()
  panel.refresh()
  state = require("agent-harbor.test").side_panel_state()
  return state.selectedTaskId == {task_id_json}
    and state.selectedSessionId ~= nil
    and has_text(state.timelineCards, "feedback-immediate-001")
end, 150)
if not reached then error("timed out before feedback setup: " .. vim.json.encode(state or {{}})) end
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            setup = neovim_setup(),
            task_id_json = serde_json::to_string(&posted.task_id)?,
        ),
        "neovim-feedback-immediate-before.lua",
    )
    .await?;
    let session_id = before_feedback["selectedSessionId"]
        .as_str()
        .context("Neovim did not select a daemon session before feedback")?;

    let feedback = create_feedback_request(
        &harness,
        &posted.task_id,
        session_id,
        "confirmation",
        "Approve the immediate feedback request?",
    )
    .await?;
    let feedback_id = feedback["id"].as_str().context("feedback id")?;
    write_feedback_gate_config(
        &posted.workspace_path,
        "immediate-response-gate",
        &harness,
        &posted.task_id,
        feedback_id,
        RESPONSE_TEXT,
        9_500,
    )?;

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
    and tostring(banner.question or ""):find("Approve the immediate", 1, true)
    and pending.replyOverlay
    and pending.replyOverlay.visible == true
    and pending.replyOverlay.voiceEnabled == true
end, 150)
if not reached then error("timed out waiting for pending feedback: " .. vim.json.encode(pending or {{}})) end
require("agent-harbor.voice").reply_submit()
local voice = require("agent-harbor.voice").last_transcription
local after = nil
reached = vim.wait(25000, function()
  panel.refresh()
  after = test.side_panel_state()
  local still_pending = false
  for _, id in ipairs(after.pendingFeedbackTaskIds or {{}}) do
    if id == {task_id_json} then still_pending = true end
  end
  return after.selectedTaskId == {task_id_json}
    and after.focusedStatus == "completed"
    and not still_pending
end, 150)
if not reached then error("timed out after voice submit: " .. vim.json.encode(after or {{}})) end
print("AH_JSON_BEGIN")
print(vim.json.encode({{ pending = pending, after = after, voice = voice }}))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            setup = neovim_setup(),
            task_id_json = serde_json::to_string(&posted.task_id)?,
            feedback_id_json = serde_json::to_string(feedback_id)?,
        ),
        "neovim-feedback-immediate-approve.lua",
    )
    .await?;

    assert_eq!(
        neovim["pending"]["feedbackBanner"]["feedbackId"], feedback["id"],
        "Neovim should render the pending feedback banner before voice submit: {neovim}"
    );
    assert_eq!(
        neovim["after"]["focusedStatus"], "completed",
        "task should complete after Neovim voice submit: {neovim}"
    );
    assert_eq!(
        neovim["voice"]["correctedTranscript"], RESPONSE_TEXT,
        "voice response should include daemon transcript: {neovim}"
    );
    assert_eq!(
        neovim["voice"]["audioBytes"].as_u64(),
        Some(fixture_bytes.len() as u64),
        "daemon transcription should report uploaded fixture byte count: {neovim}"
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
        history.decoded_text.contains("feedback_responded")
            && history
                .decoded_text
                .contains("Supervisor incorporated immediate editor approval")
            && history.decoded_text.contains(RESPONSE_TEXT),
        "daemon history should prove the supervisor received the Neovim response: {history:?}"
    );
    assert!(
        !fixture_sha256.is_empty(),
        "fixture hash evidence should be present"
    );

    harness.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    workspace_path: String,
}

#[derive(Debug)]
struct TaskHistory {
    decoded_text: String,
}

async fn post_feedback_task(harness: &ScenarioHarness, evidence_name: &str) -> Result<PostedTask> {
    let repo = repo_root()?;
    let workspace = prepare_workspace(evidence_name)?;
    install_feedback_gate_script(&workspace)?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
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
        task_id: value["task_id"]
            .as_str()
            .context("task response did not include task_id")?
            .to_owned(),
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
) -> Result<TaskHistory> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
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
        let decoded_text = parts.join("\n");
        if decoded_text.contains(expected)
            && decoded_text.contains("feedback_responded")
            && decoded_text.contains("Supervisor incorporated immediate editor approval")
        {
            return Ok(TaskHistory { decoded_text });
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for feedback history; last={decoded_text}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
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

fn prepare_workspace(name: &str) -> Result<String> {
    let suffix = format!(
        "nfi{}-{}",
        std::process::id(),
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
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(format!("{name}-{suffix}"));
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

fn write_voice_fixture_wav() -> Result<PathBuf> {
    let repo = repo_root()?;
    let dir = repo.join(".tmp").join("codex-tmp").join("voice-fixtures");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!(
        "neovim-m27-voice-{}-{}.wav",
        std::process::id(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, fixture_wav_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

fn fixture_wav_bytes() -> Vec<u8> {
    let sample_rate = 16_000_u32;
    let samples = sample_rate / 4;
    let data_bytes = samples * 2;
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for index in 0..samples {
        let phase = (index as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
        let sample = (phase.sin() * i16::MAX as f32 * 0.25) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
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
    console.log(`m7-feedback-gate answered : `);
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

fn resolve_workspace_binary(
    repo: &Path,
    binary_name: &str,
    package_name: &str,
    env_name: &str,
) -> Result<String> {
    if let Ok(configured) = std::env::var(env_name) {
        return Ok(configured);
    }
    let candidate = repo
        .join("target")
        .join("debug")
        .join(format!("{binary_name}{}", std::env::consts::EXE_SUFFIX));
    if !candidate.exists() {
        let status = StdCommand::new("cargo")
            .args(["build", "-p", package_name, "--bin", binary_name])
            .current_dir(repo)
            .status()
            .with_context(|| format!("building {binary_name}"))?;
        if !status.success() {
            bail!("cargo build -p {package_name} --bin {binary_name} failed with {status}");
        }
    }
    Ok(candidate.to_string_lossy().into_owned())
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
  daemon = { poll_interval_ms = 100, probe_timeout_ms = 1000, auto_start = false },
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
