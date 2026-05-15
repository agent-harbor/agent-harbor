// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(dead_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use ide_e2e_harness::host::EditorHost;
use ide_e2e_harness::page_objects::{
    ActiveTasksSection, ActivityCard, ActivityCardKind, ActivityTimeline, FocusedTaskHeader,
    HeaderRow, Notifications, ReplyOverlay, SIDE_PANEL_STATE_EXPR, SidePanel, TaskEntryView,
};
use ide_e2e_harness::{ScenarioHarness, Screen};
use serde_json::{Value, json};
use tokio::process::Command;
use tui_testing::vt100;

pub const SINGLE_TASK_PROMPT: &str =
    "Editor M2 manager kickoff: single task implementation then review";
pub const SINGLE_TASK_ASSERTION_ID: &str = "ide-task-single-001";
pub const SINGLE_TASK_TITLE: &str = "Implement greeting helper";
pub const EXPECTED_FILE: &str = "src/lib.rs";

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const PANEL_CONVERGENCE_TIMEOUT_MS: u64 = 15_000;
const NEOVIM_HARNESS_TIMEOUT: Duration = Duration::from_secs(60);
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub struct PostedTask {
    pub task_id: String,
}

#[derive(Debug)]
pub struct TaskHistory {
    pub session_ids: Vec<String>,
    pub total_events: usize,
    pub statuses: Vec<String>,
    pub decoded_text: String,
}

#[derive(Debug)]
pub struct PageObjectParse {
    pub panel: SidePanel,
    pub header: HeaderRow,
    pub active_tasks: ActiveTasksSection,
    pub focused_task: FocusedTaskHeader,
    pub activity_timeline: ActivityTimeline,
    pub activity_card: ActivityCard,
    pub task_entry: TaskEntryView,
    pub reply_overlay: ReplyOverlay,
    pub notifications: Notifications,
}

#[allow(dead_code)]
pub enum EditorKind {
    Emacs,
    Neovim,
}

pub struct RealPanelHost {
    kind: EditorKind,
    webui_pid_file: PathBuf,
    evidence_dir: PathBuf,
    task_id: String,
    expected_file: String,
    cached_state: Option<Value>,
    parser: vt100::Parser,
    commands: Vec<String>,
    keys: Vec<String>,
}

impl RealPanelHost {
    pub fn emacs(harness: &ScenarioHarness, task_id: &str) -> Self {
        Self::new(EditorKind::Emacs, harness, task_id)
    }

    #[allow(dead_code)]
    pub fn neovim(harness: &ScenarioHarness, task_id: &str) -> Self {
        Self::new(EditorKind::Neovim, harness, task_id)
    }

    fn new(kind: EditorKind, harness: &ScenarioHarness, task_id: &str) -> Self {
        let mut parser = vt100::Parser::new(12, 80, 0);
        parser.process(b"Agent Harbor page-object host\n");
        Self {
            kind,
            webui_pid_file: harness.webui_pid_file().to_path_buf(),
            evidence_dir: harness.evidence_dir().to_path_buf(),
            task_id: task_id.to_string(),
            expected_file: EXPECTED_FILE.to_string(),
            cached_state: None,
            parser,
            commands: Vec::new(),
            keys: Vec::new(),
        }
    }

    async fn read_state(&mut self) -> Result<Value> {
        if let Some(state) = &self.cached_state {
            return Ok(state.clone());
        }
        let state = match self.kind {
            EditorKind::Emacs => {
                run_emacs_side_panel_state(&self.webui_pid_file, &self.task_id, &self.expected_file)
                    .await?
            }
            EditorKind::Neovim => {
                run_neovim_side_panel_state(
                    &self.webui_pid_file,
                    &self.evidence_dir,
                    &self.task_id,
                    &self.expected_file,
                )
                .await?
            }
        };
        self.cached_state = Some(state.clone());
        Ok(state)
    }
}

#[async_trait]
impl EditorHost for RealPanelHost {
    async fn keys(&mut self, keys: &str) -> Result<()> {
        self.keys.push(keys.to_string());
        Ok(())
    }

    async fn execute(&mut self, command: &str) -> Result<()> {
        self.commands.push(command.to_string());
        Ok(())
    }

    async fn eval_json(&mut self, expr: &str) -> Result<Value> {
        ensure!(
            expr == SIDE_PANEL_STATE_EXPR,
            "unexpected editor eval expression {expr:?}"
        );
        self.read_state().await
    }

    fn screen(&self) -> &Screen {
        self.parser.screen()
    }

    fn normalized_screen(&self) -> String {
        self.parser
            .screen()
            .contents()
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub async fn parse_all_page_objects(host: &mut dyn EditorHost) -> Result<PageObjectParse> {
    let panel = SidePanel::parse(host).await?;
    let header = HeaderRow::parse(host).await?;
    let active_tasks = ActiveTasksSection::parse(host).await?;
    let focused_task = FocusedTaskHeader::parse(host).await?;
    let activity_timeline = ActivityTimeline::parse(host).await?;
    let activity_card = ActivityCard::parse(host).await?;
    let task_entry = TaskEntryView::parse(host).await?;
    let reply_overlay = ReplyOverlay::parse(host).await?;
    let notifications = Notifications::parse(host).await?;
    Ok(PageObjectParse {
        panel,
        header,
        active_tasks,
        focused_task,
        activity_timeline,
        activity_card,
        task_entry,
        reply_overlay,
        notifications,
    })
}

pub async fn post_single_task(
    harness: &ScenarioHarness,
    evidence_name: &str,
    assertion_id: &str,
    title: &str,
) -> Result<PostedTask> {
    let repo = repo_root()?;
    let workspace = prepare_workspace(evidence_name)?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let evidence_dir = harness.evidence_dir().join(evidence_name);
    std::fs::create_dir_all(&evidence_dir)
        .with_context(|| format!("creating {}", evidence_dir.display()))?;

    let body = json!({
        "prompt": SINGLE_TASK_PROMPT,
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
                    "--scenario",
                    harness.scenario_path(),
                    "--disable-follower",
                    "--grace-period-ms",
                    "0",
                    "--log-file",
                    evidence_dir.join("mock-agent.log"),
                    "--log-level",
                    "debug"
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
            "agentHarborTaskId": assertion_id,
            "agentHarborTaskTitle": title,
            "agentHarbor.taskId": assertion_id,
            "agentHarbor.taskTitle": title
        }
    });

    let client = http_client()?;
    let response = client
        .post(format!("{}/api/v1/tasks", harness.daemon_base_url()))
        .json(&body)
        .send()
        .await
        .context("posting single-task scenario")?;
    let status = response.status();
    let text = response.text().await.context("reading task response")?;
    if !status.is_success() {
        bail!("POST /api/v1/tasks failed with {status}: {text}");
    }
    let value: Value = serde_json::from_str(&text).context("parsing task response")?;
    let task_id = value["task_id"]
        .as_str()
        .context("task response did not include task_id")?
        .to_owned();
    Ok(PostedTask { task_id })
}

pub async fn all_task_history(harness: &ScenarioHarness, task_id: &str) -> Result<TaskHistory> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(15);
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
        let mut session_ids = Vec::new();
        for session in sessions["sessions"]
            .as_array()
            .context("task sessions did not contain sessions[]")?
        {
            if let Some(id) = session["id"].as_str() {
                session_ids.push(id.to_owned());
            }
        }

        let mut decoded_text_parts = Vec::new();
        let mut statuses = Vec::new();
        let mut total_events = 0usize;
        let mut terminal = false;
        for session_id in &session_ids {
            let history: Value = client
                .get(format!(
                    "{}/api/v1/sessions/{}/events/history?limit=200",
                    harness.daemon_base_url(),
                    session_id
                ))
                .send()
                .await
                .with_context(|| format!("requesting history for {session_id}"))?
                .error_for_status()
                .with_context(|| format!("history status for {session_id}"))?
                .json()
                .await
                .with_context(|| format!("parsing history for {session_id}"))?;
            total_events += history["total_count"].as_u64().unwrap_or_default() as usize;
            for event in history["events"].as_array().into_iter().flatten() {
                collect_decoded_text(event, &mut decoded_text_parts);
                if event["type"].as_str() == Some("status") {
                    if let Some(status) = event["status"].as_str() {
                        if !statuses.iter().any(|existing| existing == status) {
                            statuses.push(status.to_owned());
                        }
                        terminal |=
                            matches!(status, "completed" | "failed" | "cancelled" | "stopped");
                    }
                }
            }
        }

        let output = TaskHistory {
            session_ids,
            total_events,
            statuses,
            decoded_text: decoded_text_parts.join("\n"),
        };
        if output.total_events > 0 && terminal {
            return Ok(output);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for daemon task history; last={output:?}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub async fn task_sessions(harness: &ScenarioHarness, task_id: &str) -> Result<Value> {
    let client = http_client()?;
    let value: Value = client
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
    Ok(value["sessions"].clone())
}

pub async fn task_diff_files(harness: &ScenarioHarness, task_id: &str) -> Result<Vec<String>> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let diff: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}/diff",
                harness.daemon_base_url()
            ))
            .send()
            .await
            .context("requesting task diff")?
            .error_for_status()
            .context("task diff status")?
            .json()
            .await
            .context("parsing task diff")?;
        let files = diff_files_from_value(&diff);
        if files.iter().any(|file| file == EXPECTED_FILE) {
            return Ok(files);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for daemon task diff to include {EXPECTED_FILE}; last={diff}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub fn assert_page_objects_match_daemon(
    parsed: &PageObjectParse,
    posted: &PostedTask,
    daemon: &TaskHistory,
    daemon_sessions: &Value,
    daemon_diff_files: &[String],
    require_daemon_diff_state: bool,
) -> Result<()> {
    parsed.header.assert_connected()?;
    parsed.panel.assert_selected_task(&posted.task_id)?;
    parsed.panel.assert_modified_file(EXPECTED_FILE)?;
    if require_daemon_diff_state {
        parsed.panel.assert_daemon_diff_file(EXPECTED_FILE)?;
    }
    parsed.active_tasks.assert_count_matches_rows()?;
    parsed.active_tasks.assert_contains_task(&posted.task_id)?;
    parsed.focused_task.assert_task(&posted.task_id, SINGLE_TASK_TITLE)?;
    ensure!(
        parsed.focused_task.status.as_deref() == Some("completed"),
        "focused task status should be completed: {:?}",
        parsed.focused_task
    );
    ensure!(
        parsed.activity_timeline.event_count == daemon.total_events,
        "timeline event count should match daemon history: parsed={}, daemon={}",
        parsed.activity_timeline.event_count,
        daemon.total_events
    );

    let daemon_session_ids: HashSet<_> = daemon.session_ids.iter().map(String::as_str).collect();
    ensure!(
        parsed
            .activity_timeline
            .session_ids()
            .iter()
            .all(|session_id| daemon_session_ids.contains(session_id)),
        "timeline cards should belong to daemon sessions: parsed={:?}, daemon={:?}",
        parsed.activity_timeline.session_ids(),
        daemon_session_ids
    );

    let rendered_statuses = parsed
        .activity_timeline
        .cards
        .iter()
        .filter(|card| card.event_type == "status")
        .filter_map(|card| card.summary.strip_prefix("Status: "))
        .collect::<HashSet<_>>();
    for expected_status in &daemon.statuses {
        ensure!(
            rendered_statuses.contains(expected_status.as_str()),
            "rendered statuses should include daemon status {expected_status}: {:?}",
            rendered_statuses
        );
    }

    let card_kinds = parsed
        .activity_timeline
        .cards
        .iter()
        .map(|card| card.kind.clone())
        .collect::<HashSet<_>>();
    for expected_kind in [
        ActivityCardKind::Edited,
        ActivityCardKind::Log,
        ActivityCardKind::Status,
        ActivityCardKind::ToolResult,
    ] {
        ensure!(
            card_kinds.contains(&expected_kind),
            "missing expected card kind {expected_kind:?}: {card_kinds:?}"
        );
    }

    parsed.activity_timeline.assert_card_sequence(&[
        "implementation-review pipeline",
        EXPECTED_FILE,
        "Review approved",
        "Supervisor marked ide-task-single-001",
    ])?;
    for snippet in [
        EXPECTED_FILE,
        "Review approved",
        "Supervisor marked ide-task-single-001",
    ] {
        ensure!(
            daemon.decoded_text.contains(snippet),
            "daemon history should contain scenario snippet {snippet:?}"
        );
    }

    for file in daemon_diff_files {
        ensure!(
            parsed.panel.modified_files.iter().any(|rendered| rendered == file),
            "rendered modified files should include daemon diff file {file}: {:?}",
            parsed.panel.modified_files
        );
        if require_daemon_diff_state {
            ensure!(
                parsed.panel.daemon_diff_modified_files.iter().any(|rendered| rendered == file),
                "daemon diff files should include daemon diff file {file}: {:?}",
                parsed.panel.daemon_diff_modified_files
            );
        }
    }

    let daemon_branch_ids = branch_ids_from_sessions(daemon_sessions);
    let row = parsed
        .active_tasks
        .task_by_id(&posted.task_id)
        .context("expected posted task row")?;
    let row_session_ids = row.session_ids.iter().map(String::as_str).collect::<HashSet<_>>();
    ensure!(
        row_session_ids == daemon_session_ids,
        "task row session ids should match daemon sessions: row={row_session_ids:?}, daemon={daemon_session_ids:?}"
    );
    if daemon_branch_ids.is_empty() {
        ensure!(
            parsed.panel.selected_branch_id.is_none() && row.branch_ids.is_empty(),
            "branch metadata should be absent when daemon sessions omit it: selected={:?}, row={:?}",
            parsed.panel.selected_branch_id,
            row.branch_ids
        );
    } else {
        let rendered_branch_ids = row.branch_ids.iter().map(String::as_str).collect::<HashSet<_>>();
        ensure!(
            daemon_branch_ids.is_subset(&rendered_branch_ids),
            "rendered branch ids should include daemon branches: rendered={rendered_branch_ids:?}, daemon={daemon_branch_ids:?}"
        );
        ensure!(
            parsed
                .panel
                .selected_branch_id
                .as_deref()
                .is_some_and(|branch| daemon_branch_ids.contains(branch)),
            "selected branch should match daemon branches: selected={:?}, daemon={daemon_branch_ids:?}",
            parsed.panel.selected_branch_id
        );
    }

    ensure!(
        parsed
            .activity_card
            .session_id
            .as_deref()
            .is_some_and(|id| daemon_session_ids.contains(id)),
        "ActivityCard::parse should return a daemon-backed card: {:?}",
        parsed.activity_card
    );
    ensure!(
        !parsed.task_entry.visible,
        "single-task side panel should not show task-entry view by default"
    );
    ensure!(
        !parsed.reply_overlay.visible,
        "single-task side panel should not show reply overlay without pending feedback"
    );
    ensure!(
        parsed.notifications.pending_feedback_task_ids.is_empty(),
        "single-task scenario should not leave pending feedback notifications: {:?}",
        parsed.notifications
    );
    Ok(())
}

pub fn configure_short_socket_dir() -> Result<()> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| std::env::var("UID").map(|uid| format!("/run/user/{uid}")))
        .unwrap_or_else(|_| "/dev/shm".to_string());
    let socket_dir = PathBuf::from(runtime_dir).join("ahs");
    std::fs::create_dir_all(&socket_dir)
        .with_context(|| format!("creating {}", socket_dir.display()))?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

pub fn scenario_path(name: &str) -> PathBuf {
    repo_root()
        .expect("repo root")
        .join("tests")
        .join("ide-e2e")
        .join("scenarios")
        .join(name)
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
}

async fn run_emacs_side_panel_state(
    webui_pid_file: &Path,
    task_id: &str,
    expected_file: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let expression = format!(
        r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-wait-single {task_id_json} {file_json} 15.0)))
"#,
        task_id_json = serde_json::to_string(task_id)?,
        file_json = serde_json::to_string(expected_file)?,
    );

    let output = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("-L")
        .arg(&emacs_tests_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", webui_pid_file)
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

async fn run_neovim_side_panel_state(
    webui_pid_file: &Path,
    evidence_dir: &Path,
    task_id: &str,
    expected_file: &str,
) -> Result<Value> {
    let lua_source = format!(
        r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 100,
    probe_timeout_ms = 1000,
    auto_start = false,
  }},
  panel = {{
    refresh_interval_ms = 100,
    history_limit = 200,
    mode = "split",
  }},
}})

vim.cmd("AgentHarbor")

local task_id = {task_id_json}
local expected_file = {file_json}
local panel = require("agent-harbor.panel")
panel.select_task(task_id)
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
local test = require("agent-harbor.test")
local state = nil
local next_refresh_ms = 0
local function has_file(files)
  for _, file in ipairs(files or {{}}) do
    if file == expected_file then
      return true
    end
  end
  return false
end

local function has_text(cards, text)
  for _, card in ipairs(cards or {{}}) do
    if tostring(card.text or ""):find(text, 1, true) then
      return true
    end
  end
  return false
end

local reached = vim.wait({panel_convergence_timeout_ms}, function()
  local now = vim.uv.now()
  if now >= next_refresh_ms then
    panel.refresh()
    next_refresh_ms = now + 200
  end
  state = test.side_panel_state()
  return state.daemon.state == "connected"
    and state.selectedTaskId == task_id
    and state.focusedStatus == "completed"
    and (state.timelineEventCount or 0) > 0
    and state.daemonDiff
    and state.daemonDiff.ok == true
    and has_file(state.daemonDiffModifiedFiles)
    and has_text(state.timelineCards, "Review approved")
    and has_text(state.timelineCards, "Supervisor marked ide-task-single-001")
end, 100)
if not reached then
  error("timed out after {panel_convergence_timeout_ms} ms waiting for Neovim side panel state: " .. vim.json.encode(state or {{}}))
end

panel.refresh()
state = test.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
        task_id_json = serde_json::to_string(task_id)?,
        file_json = serde_json::to_string(expected_file)?,
        panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
    );

    run_neovim_json(
        webui_pid_file,
        evidence_dir,
        &lua_source,
        "page-object-neovim.lua",
    )
    .await
}

async fn run_neovim_json(
    webui_pid_file: &Path,
    evidence_dir: &Path,
    lua_source: &str,
    script_name: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let script = evidence_dir.join(script_name);
    let log = evidence_dir.join(format!("{script_name}.log"));
    let stdout_path = evidence_dir.join(format!("{script_name}.stdout"));
    let stderr_path = evidence_dir.join(format!("{script_name}.stderr"));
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
        .env("AH_WEBUI_PID_FILE", webui_pid_file)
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
                "Neovim timed out after {:?}; killed process; log: {} ({} bytes)",
                NEOVIM_HARNESS_TIMEOUT,
                log.display(),
                std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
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
            std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}")).with_context(|| {
        format!(
            "extracting marked JSON from Neovim output; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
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
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing marked JSON payload")
}

fn prepare_workspace(name: &str) -> Result<String> {
    let suffix = format!(
        "{}{}-{}-{}",
        sanitize_filename(name).chars().take(3).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed),
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    );
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| std::env::var("UID").map(|uid| format!("/run/user/{uid}")))
        .unwrap_or_else(|_| "/dev/shm".to_string());
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(suffix);
    std::fs::create_dir_all(workspace.join("src"))
        .with_context(|| format!("creating {}", workspace.display()))?;
    std::fs::write(
        workspace.join("Cargo.toml"),
        "[package]\nname = \"editor-single-task-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    std::fs::write(
        workspace.join("src").join("lib.rs"),
        "pub fn greet(name: &str) -> String {\n    todo!(\"implement greeting\")\n}\n",
    )?;
    git(&workspace, &["init"])?;
    git(
        &workspace,
        &["config", "user.email", "ide-e2e@example.invalid"],
    )?;
    git(&workspace, &["config", "user.name", "IDE E2E"])?;
    git(&workspace, &["add", "."])?;
    git(&workspace, &["commit", "-m", "initial fixture"])?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn git(workspace: &Path, args: &[&str]) -> Result<()> {
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(workspace)
        .output()
        .with_context(|| format!("running git {args:?} in {}", workspace.display()))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed with {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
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
    let candidate = repo.join("target").join("debug").join(binary_name);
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

fn branch_ids_from_sessions(sessions: &Value) -> HashSet<&str> {
    sessions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| {
            session["agentfsBranchId"]
                .as_str()
                .or_else(|| session["agentfs_branch_id"].as_str())
        })
        .collect()
}

fn diff_files_from_value(diff: &Value) -> Vec<String> {
    let mut files = HashSet::new();
    if let Some(untracked) = diff["untracked_files"].as_array() {
        for file in untracked.iter().filter_map(Value::as_str) {
            files.insert(file.to_owned());
        }
    }
    if let Some(stat) = diff["stat"].as_str() {
        for line in stat.lines() {
            if let Some((path, _rest)) = line.split_once('|') {
                let path = path.trim();
                if !path.is_empty() {
                    files.insert(path.to_owned());
                }
            }
        }
    }
    let mut out = files.into_iter().collect::<Vec<_>>();
    out.sort();
    out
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
    if bytes.is_empty() {
        None
    } else {
        String::from_utf8(bytes).ok()
    }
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
