// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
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
use ide_e2e_harness::{ScenarioHarness, Screen, resolve_or_build_workspace_binary};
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
const TASK_HISTORY_TERMINAL_TIMEOUT: Duration = Duration::from_secs(120);
const TASK_HISTORY_OBSERVING_TIMEOUT: Duration = Duration::from_secs(120);
const TASK_DIFF_TIMEOUT: Duration = Duration::from_secs(60);
// PLANNING strategy spawns four sequential child ACP sessions (implementation,
// coordinator, reviewer, supervisor) on top of the outer manager session.
// Each session takes ~6 seconds (PTY spawn + ACP init + scenario stream),
// so a single-iteration multi-role run lands around 25–30 seconds end-to-end
// before the OUTER task is marked completed in the database. The panel then
// needs at least one full refresh cycle to observe the terminal state and
// pull in the fanned-out timeline cards. 60 s gives that whole pipeline
// comfortable head-room without weakening any of the lua assertions.
const PANEL_CONVERGENCE_TIMEOUT_MS: u64 = 60_000;
const NEOVIM_HARNESS_TIMEOUT: Duration = Duration::from_secs(120);
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub struct PostedTask {
    pub task_id: String,
    pub workspace_path: String,
}

#[derive(Debug)]
pub struct TaskHistory {
    pub session_ids: Vec<String>,
    pub total_events: usize,
    pub event_count_by_session: HashMap<String, usize>,
    pub statuses_by_session: HashMap<String, Vec<String>>,
    pub text_by_session: HashMap<String, String>,
    pub card_kinds_by_session: HashMap<String, HashSet<ActivityCardKind>>,
    pub statuses: Vec<String>,
    pub decoded_text: String,
}

#[derive(Debug)]
pub struct TaskHistoryBySession {
    pub session_ids: Vec<String>,
    pub total_events: usize,
    pub statuses: Vec<String>,
    pub decoded_text: String,
    pub event_count_by_session: HashMap<String, usize>,
    pub text_by_session: HashMap<String, String>,
    pub roles_by_session: HashMap<String, String>,
    pub branch_ids: HashSet<String>,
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

    /// Drop the cached side-panel state so the next parse re-queries the live
    /// editor. `read_state` memoises its result for the lifetime of the host, so
    /// any convergence loop that re-parses to observe newly-rendered events must
    /// invalidate the cache between iterations or it will keep seeing the first
    /// snapshot forever.
    pub fn invalidate_cache(&mut self) {
        self.cached_state = None;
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

fn selected_session_id(parsed: &PageObjectParse) -> Result<&str> {
    parsed
        .panel
        .selected_session_id
        .as_deref()
        .context("panel did not expose selectedSessionId")
}

fn selected_timeline_event_count(parsed: &PageObjectParse, daemon: &TaskHistory) -> Result<usize> {
    let selected_session_id = selected_session_id(parsed)?;
    daemon
        .event_count_by_session
        .get(selected_session_id)
        .copied()
        .with_context(|| {
            format!(
                "selected session {selected_session_id} missing from daemon history counts: {:?}",
                daemon.event_count_by_session
            )
        })
}

fn selected_session_statuses<'a>(
    parsed: &PageObjectParse,
    daemon: &'a TaskHistory,
) -> Result<&'a [String]> {
    let selected_session_id = selected_session_id(parsed)?;
    daemon
        .statuses_by_session
        .get(selected_session_id)
        .map(Vec::as_slice)
        .with_context(|| {
            format!(
                "selected session {selected_session_id} missing from daemon status map: {:?}",
                daemon.statuses_by_session
            )
        })
}

fn selected_session_text<'a>(parsed: &PageObjectParse, daemon: &'a TaskHistory) -> Result<&'a str> {
    let selected_session_id = selected_session_id(parsed)?;
    daemon
        .text_by_session
        .get(selected_session_id)
        .map(String::as_str)
        .with_context(|| {
            format!(
                "selected session {selected_session_id} missing from daemon text map: {:?}",
                daemon.text_by_session.keys().collect::<Vec<_>>()
            )
        })
}

fn selected_session_card_kinds<'a>(
    parsed: &PageObjectParse,
    daemon: &'a TaskHistory,
) -> Result<&'a HashSet<ActivityCardKind>> {
    let selected_session_id = selected_session_id(parsed)?;
    daemon.card_kinds_by_session.get(selected_session_id).with_context(|| {
        format!(
            "selected session {selected_session_id} missing from daemon kind map: {:?}",
            daemon.card_kinds_by_session.keys().collect::<Vec<_>>()
        )
    })
}

/// Re-parse the editor page objects and re-snapshot the daemon history until
/// the panel's rendered timeline `event_count` matches the selected daemon
/// session's history count, returning both once they converge.
///
/// Sub-agent fan-out (child sessions wrapping their events into the parent
/// session via `register_parent_session`) is asynchronous, so the parent's
/// `total_count` keeps growing for a fraction of a second after the terminal
/// status event lands, and the editor panel needs at least one refresh cycle to
/// render each new burst. The side panel intentionally renders only the
/// selected stream in its timeline while task rows expose every task session, so
/// the convergence target is the selected session count rather than the
/// task-wide aggregate. A single parse/snapshot pair still races against both
/// sides and can observe the panel mid-render. Polling until they agree pins the
/// comparison to the converged state without weakening the stream assertion.
/// The deadline is the same generous budget used for the rest of this pipeline
/// so a loaded CI host still converges.
pub async fn parse_until_timeline_matches_daemon(
    host: &mut RealPanelHost,
    harness: &ScenarioHarness,
    task_id: &str,
) -> Result<(PageObjectParse, TaskHistory)> {
    let deadline = Instant::now() + Duration::from_millis(PANEL_CONVERGENCE_TIMEOUT_MS);
    let mut last_missing_selected_session = None;
    loop {
        // Snapshot the daemon first, then the panel. The panel reads its
        // timeline live, so parsing after the daemon snapshot means the panel
        // can observe a newer selected stream than this daemon snapshot
        // contains. Treat that as another convergence state and retry with a
        // fresh task-session snapshot instead of failing the first miss.
        let daemon = all_task_history(harness, task_id).await?;
        // Force a fresh editor query each iteration; `read_state` memoises.
        host.invalidate_cache();
        let parsed = parse_all_page_objects(host).await?;
        let selected_session = parsed.panel.selected_session_id.clone();
        let expected_events = match selected_timeline_event_count(&parsed, &daemon) {
            Ok(expected_events) => expected_events,
            Err(err) => {
                last_missing_selected_session = Some(format!("{err:#}"));
                if Instant::now() >= deadline {
                    bail!(
                        "timed out waiting for selected panel session to appear in daemon history: \
                         selected_session={selected_session:?}, daemon_sessions={:?}, last_error={}",
                        daemon.session_ids,
                        last_missing_selected_session.as_deref().unwrap_or("unknown")
                    );
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
        };
        let focused_status = parsed.focused_task.status.clone();
        if parsed.activity_timeline.event_count == expected_events
            && focused_status.as_deref() == Some("completed")
        {
            return Ok((parsed, daemon));
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for panel timeline to catch up to daemon history: \
                 parsed={}, selected_daemon={}, task_daemon={}, selected_session={:?}, focused_status={:?}, last_missing_selected_session={:?}",
                parsed.activity_timeline.event_count,
                expected_events,
                daemon.total_events,
                selected_session,
                focused_status,
                last_missing_selected_session
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub async fn post_single_task(
    harness: &ScenarioHarness,
    evidence_name: &str,
    assertion_id: &str,
    title: &str,
) -> Result<PostedTask> {
    let _repo = repo_root()?;
    let workspace = prepare_workspace(evidence_name)?;
    let mock_agent = resolve_or_build_workspace_binary("mock-agent")?;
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
    Ok(PostedTask {
        task_id,
        workspace_path: workspace,
    })
}

pub async fn post_task_with_roles(
    harness: &ScenarioHarness,
    evidence_name: &str,
    prompt: &str,
    assertion_id: &str,
    title: &str,
    roles: &[&str],
) -> Result<PostedTask> {
    post_task_with_roles_inner(
        harness,
        evidence_name,
        prompt,
        assertion_id,
        title,
        roles,
        false,
    )
    .await
}

pub async fn post_task_with_roles_and_feedback_gate(
    harness: &ScenarioHarness,
    evidence_name: &str,
    prompt: &str,
    assertion_id: &str,
    title: &str,
    roles: &[&str],
) -> Result<PostedTask> {
    post_task_with_roles_inner(
        harness,
        evidence_name,
        prompt,
        assertion_id,
        title,
        roles,
        true,
    )
    .await
}

async fn post_task_with_roles_inner(
    harness: &ScenarioHarness,
    evidence_name: &str,
    prompt: &str,
    assertion_id: &str,
    title: &str,
    roles: &[&str],
    install_feedback_gate: bool,
) -> Result<PostedTask> {
    ensure!(
        !roles.is_empty(),
        "scenario task should include at least one role"
    );
    let _repo = repo_root()?;
    let workspace = prepare_workspace(evidence_name)?;
    if install_feedback_gate {
        install_feedback_gate_script(&workspace)?;
    }
    let mock_agent = resolve_or_build_workspace_binary("mock-agent")?;
    let evidence_dir = harness.evidence_dir().join(evidence_name);
    std::fs::create_dir_all(&evidence_dir)
        .with_context(|| format!("creating {}", evidence_dir.display()))?;

    let agents = roles
        .iter()
        .map(|role| {
            json!({
                "type": "acp",
                "acpStdioLaunchCommand": {
                    "binary": mock_agent,
                    "args": [
                        "--scenario",
                        harness.scenario_path(),
                        "--disable-follower",
                        "--role",
                        role,
                        "--grace-period-ms",
                        "0",
                        "--log-file",
                        evidence_dir.join(format!("mock-agent-{role}.log")),
                        "--log-level",
                        "debug"
                    ]
                }
            })
        })
        .collect::<Vec<_>>();

    let body = json!({
        "prompt": prompt,
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": agents,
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
        .context("posting multi-role scenario task")?;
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
    Ok(PostedTask {
        task_id,
        workspace_path: workspace,
    })
}

pub async fn create_feedback_request(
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
        .json(&json!({
            "type": feedback_type,
            "question": question,
            "sessionId": session_id,
        }))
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

pub async fn respond_feedback(
    harness: &ScenarioHarness,
    task_id: &str,
    feedback_id: &str,
    response_text: &str,
) -> Result<Value> {
    let response = http_client()?
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}/respond",
            harness.daemon_base_url()
        ))
        .json(&json!({
            "response": { "confirmed": true },
            "comment": response_text,
        }))
        .send()
        .await
        .context("responding to feedback request")?;
    let status = response.status();
    let body = response.text().await.context("reading feedback respond body")?;
    if !status.is_success() {
        // The problem body names the conflicting state ("Cannot respond to
        // feedback request in 'X' status with different input"); surfacing it
        // is what distinguishes an already-answered retry from a genuinely
        // unexpected state.
        anyhow::bail!("feedback respond status {status}: {body}");
    }
    serde_json::from_str(&body).context("parsing feedback response")
}

pub async fn get_feedback(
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

pub fn write_feedback_gate_config(
    workspace: &str,
    gate_name: &str,
    harness: &ScenarioHarness,
    task_id: &str,
    feedback_id: &str,
    expected_text: &str,
    timeout_ms: u64,
) -> Result<()> {
    let feedback_dir = Path::new(workspace).join(".ah").join("feedback");
    std::fs::create_dir_all(&feedback_dir)
        .with_context(|| format!("creating {}", feedback_dir.display()))?;
    std::fs::write(
        feedback_dir.join(format!("{gate_name}.json")),
        serde_json::to_string_pretty(&json!({
            "daemonBaseUrl": harness.daemon_base_url(),
            "taskId": task_id,
            "feedbackId": feedback_id,
            "expectedText": expected_text,
            "timeoutMs": timeout_ms,
        }))?,
    )
    .with_context(|| format!("writing feedback gate config in {}", feedback_dir.display()))?;
    Ok(())
}

pub async fn all_task_history(harness: &ScenarioHarness, task_id: &str) -> Result<TaskHistory> {
    let client = http_client()?;
    let deadline = Instant::now() + TASK_HISTORY_TERMINAL_TIMEOUT;
    loop {
        let task_status = task_status(&client, harness, task_id).await?;
        let sessions: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}/sessions",
                harness.daemon_base_url()
            ))
            .send()
            .await
            .with_context(|| {
                format!(
                    "requesting task sessions ({})",
                    harness.daemon_liveness_summary()
                )
            })?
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
        let mut event_count_by_session = HashMap::new();
        let mut statuses_by_session = HashMap::new();
        let mut text_by_session = HashMap::new();
        let mut card_kinds_by_session = HashMap::new();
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
            let count = history["total_count"].as_u64().unwrap_or_default() as usize;
            event_count_by_session.insert(session_id.clone(), count);
            total_events += count;
            let mut session_statuses = Vec::new();
            let mut session_text_parts = Vec::new();
            let mut session_card_kinds = HashSet::new();
            for event in history["events"].as_array().into_iter().flatten() {
                collect_decoded_text(event, &mut decoded_text_parts);
                collect_decoded_text(event, &mut session_text_parts);
                let effective_event = effective_session_event(event);
                if let Some(event_type) = effective_event["type"].as_str() {
                    session_card_kinds.insert(ActivityCardKind::from_event_type(event_type));
                }
                if effective_event["type"].as_str() == Some("status") {
                    if let Some(status) = effective_event["status"].as_str() {
                        if !statuses.iter().any(|existing| existing == status) {
                            statuses.push(status.to_owned());
                        }
                        if !session_statuses.iter().any(|existing| existing == status) {
                            session_statuses.push(status.to_owned());
                        }
                        terminal |= matches!(
                            status,
                            "completed" | "failed" | "cancelled" | "stopped" | "interrupted"
                        );
                    }
                }
            }
            statuses_by_session.insert(session_id.clone(), session_statuses);
            text_by_session.insert(session_id.clone(), session_text_parts.join("\n"));
            card_kinds_by_session.insert(session_id.clone(), session_card_kinds);
        }

        let output = TaskHistory {
            session_ids,
            total_events,
            event_count_by_session,
            statuses_by_session,
            text_by_session,
            card_kinds_by_session,
            statuses,
            decoded_text: decoded_text_parts.join("\n"),
        };
        if output.total_events > 0 && terminal && is_terminal_task_status(&task_status) {
            return Ok(output);
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for daemon task history; task_status={task_status:?}, last={output:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn task_status(
    client: &reqwest::Client,
    harness: &ScenarioHarness,
    task_id: &str,
) -> Result<String> {
    let task: Value = client
        .get(format!(
            "{}/api/v1/tasks/{task_id}",
            harness.daemon_base_url()
        ))
        .send()
        .await
        .with_context(|| format!("requesting task {task_id} for history convergence"))?
        .error_for_status()
        .with_context(|| format!("task status for {task_id}"))?
        .json()
        .await
        .with_context(|| format!("parsing task {task_id} status"))?;
    Ok(task.get("status").and_then(Value::as_str).unwrap_or("").to_owned())
}

fn is_terminal_task_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "stopped" | "interrupted"
    )
}

/// The statuses a task can never leave.
///
/// `stopped` is deliberately absent even though [`is_terminal_task_status`]
/// counts it: the specified lifecycle is `stopping -> stopped -> completed |
/// failed | cancelled` (`specs/REST-Service/API.md:544`), so a
/// `stopped` task is still on its way somewhere. `interrupted` is absent for
/// the same reason: it is dormant and resumable, as `stopped` is
/// (`specs/Session-Activity-States.md` § How an execution ends).
fn is_final_task_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

/// What one poll of a task's status means for a caller waiting on
/// `expected`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatusPoll {
    /// The task reached the status the caller is waiting for.
    Reached,
    /// The task may still reach it.
    Pending,
    /// The task reached a DIFFERENT final status, so waiting is pointless.
    UnexpectedFinal,
}

/// Classify one observed status against the one a caller is waiting for.
///
/// Split out from the polling loop so the decision can be tested without a
/// daemon: it is the whole difference between a precise failure and a
/// two-minute timeout.
pub fn classify_task_status(observed: &str, expected: &str) -> TaskStatusPoll {
    if observed == expected {
        TaskStatusPoll::Reached
    } else if is_final_task_status(observed) {
        TaskStatusPoll::UnexpectedFinal
    } else {
        TaskStatusPoll::Pending
    }
}

pub async fn task_history_until(
    harness: &ScenarioHarness,
    task_id: &str,
    min_sessions: usize,
    required_snippets: &[&str],
) -> Result<TaskHistoryBySession> {
    task_history_observing(harness, task_id, min_sessions, required_snippets, true).await
}

/// Wait until every session's history `total_count` has stayed the same for
/// `STABLE_TICKS` consecutive polls (default 200 ms apart), then return the
/// settled `TaskHistoryBySession`.
///
/// The AgentHarbor executor (`taskExecutor.engine == "agent-harbor"`) spawns
/// a chain of sub-agent tasks (implementation / coordinator / reviewer /
/// supervisor) under the manager's first session.  Those sub-agents fan their
/// own events back into the parent session via the daemon's
/// `register_parent_session` plumbing, so the parent's
/// `/api/v1/sessions/{id}/events/history?total_count` keeps growing well
/// after the manager's *own* sessions have reached a terminal status.
///
/// `task_history_until` returns as soon as the manager's sessions are
/// terminal — but real editor panels read `timelineEventCount` live from the
/// same endpoint, so they observe the *current* (post-fan-out) count while
/// the harness snapshot still holds the early count.  This is the source of
/// the `panel=60, history={...: 24, ...: 20}` mismatch that
/// `scenario_all_editors_stream_switching` keeps hitting.
///
/// Use this helper instead of `task_history_until` whenever a test will later
/// compare a frozen `event_count_by_session` snapshot against an editor's
/// live panel state.
pub async fn task_history_settled(
    harness: &ScenarioHarness,
    task_id: &str,
    min_sessions: usize,
    required_snippets: &[&str],
) -> Result<TaskHistoryBySession> {
    const STABLE_TICKS: usize = 40;
    const POLL_INTERVAL: Duration = Duration::from_millis(500);
    // The AgentHarbor executor's full sub-task chain
    // (implementation → coordinator → reviewer → supervisor) typically
    // completes ~35 s after task creation; `task_history_until` already
    // waits for the manager's *own* sessions to reach terminal status,
    // but fan-out from those sub-agents keeps appending events to the
    // parent session in bursts every ~7 s as each downstream sub-task
    // finishes its own ACP turn.  We additionally wait for the parent
    // task itself to reach a terminal status (signals the AgentHarbor
    // executor has drained), then require `event_count_by_session` to
    // stay byte-for-byte stable across `STABLE_TICKS` consecutive polls
    // before returning.  `STABLE_TICKS * POLL_INTERVAL = 20 s` is sized
    // to bridge the longest observed inter-sub-task quiet window so the
    // detector cannot return mid-chain during a transient lull (the
    // failing run showed a 21 s gap between successive sub-agent
    // event bursts).  Give the whole wait 120 s of head-room so the
    // panel and the harness see the same post-fan-out counts even on
    // slower CI hosts.
    const STABILISE_TIMEOUT: Duration = Duration::from_secs(120);

    let mut history = task_history_until(harness, task_id, min_sessions, required_snippets).await?;
    let stabilise_deadline = Instant::now() + STABILISE_TIMEOUT;

    // First: wait for the parent task itself to reach a terminal status.
    // While the AgentHarbor executor is still running it keeps spawning
    // sub-tasks whose events fan-out into the parent session — the
    // per-session counts are only meaningful after the executor drains.
    let client = http_client()?;
    let task_url = format!("{}/api/v1/tasks/{task_id}", harness.daemon_base_url());
    while Instant::now() < stabilise_deadline {
        let task: Value = client
            .get(&task_url)
            .send()
            .await
            .with_context(|| format!("requesting task {task_id} for terminal check"))?
            .error_for_status()
            .with_context(|| format!("task status for {task_id}"))?
            .json()
            .await
            .with_context(|| format!("parsing task {task_id} status"))?;
        let status = task.get("status").and_then(Value::as_str).unwrap_or("");
        if matches!(
            status,
            "completed" | "failed" | "cancelled" | "stopped" | "interrupted"
        ) {
            break;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }

    // Second: require N consecutive polls with identical per-session
    // counts.  Once the executor is terminal no new events should land,
    // so this normally converges in `STABLE_TICKS * POLL_INTERVAL` (2.5 s
    // by default).
    let mut stable = 0usize;
    while stable < STABLE_TICKS && Instant::now() < stabilise_deadline {
        tokio::time::sleep(POLL_INTERVAL).await;
        // Reuse `task_history_observing` to keep the snippet/terminal
        // requirements satisfied while we measure stability; passing the
        // same required_snippets keeps the early-exit fast path so this
        // helper degrades to a single extra poll when the executor has
        // already drained.
        let next =
            task_history_observing(harness, task_id, min_sessions, required_snippets, true).await?;
        if next.event_count_by_session == history.event_count_by_session {
            stable += 1;
        } else {
            stable = 0;
        }
        history = next;
    }
    Ok(history)
}

pub async fn task_history_observing(
    harness: &ScenarioHarness,
    task_id: &str,
    min_sessions: usize,
    required_snippets: &[&str],
    require_terminal_sessions: bool,
) -> Result<TaskHistoryBySession> {
    let client = http_client()?;
    let deadline = Instant::now() + TASK_HISTORY_OBSERVING_TIMEOUT;
    loop {
        let sessions: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}/sessions",
                harness.daemon_base_url()
            ))
            .send()
            .await
            .with_context(|| {
                format!(
                    "requesting task sessions ({})",
                    harness.daemon_liveness_summary()
                )
            })?
            .error_for_status()
            .context("task sessions status")?
            .json()
            .await
            .context("parsing task sessions")?;

        let mut session_ids = Vec::new();
        let mut branch_ids = HashSet::new();
        let mut roles_by_session = HashMap::new();
        for session in sessions["sessions"]
            .as_array()
            .context("task sessions did not contain sessions[]")?
        {
            if let Some(id) = session["id"].as_str() {
                session_ids.push(id.to_owned());
                if let Some(role) = session["role"].as_str().filter(|role| !role.is_empty()) {
                    roles_by_session.insert(id.to_owned(), role.to_owned());
                }
            }
            if let Some(branch) = session["agentharborfsBranchId"]
                .as_str()
                .or_else(|| session["agentharborfs_branch_id"].as_str())
            {
                branch_ids.insert(branch.to_owned());
            }
        }

        let mut decoded_text_parts = Vec::new();
        let mut statuses = Vec::new();
        let mut terminal_session_count = 0usize;
        let mut total_events = 0usize;
        let mut event_count_by_session = HashMap::new();
        let mut text_by_session = HashMap::new();
        for session_id in &session_ids {
            let history: Value = client
                .get(format!(
                    "{}/api/v1/sessions/{}/events/history?limit=300",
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
            let count = history["total_count"].as_u64().unwrap_or_default() as usize;
            event_count_by_session.insert(session_id.clone(), count);
            total_events += count;

            let mut session_text_parts = Vec::new();
            let mut session_reached_terminal_status = false;
            for event in history["events"].as_array().into_iter().flatten() {
                collect_decoded_text(event, &mut decoded_text_parts);
                collect_decoded_text(event, &mut session_text_parts);
                if event["type"].as_str() == Some("status") {
                    if let Some(status) = event["status"].as_str() {
                        if !statuses.iter().any(|existing| existing == status) {
                            statuses.push(status.to_owned());
                        }
                        session_reached_terminal_status |= matches!(
                            status,
                            "completed" | "failed" | "cancelled" | "stopped" | "interrupted"
                        );
                    }
                }
            }
            if session_reached_terminal_status {
                terminal_session_count += 1;
            }
            text_by_session.insert(session_id.clone(), session_text_parts.join("\n"));
        }

        let output = TaskHistoryBySession {
            session_ids,
            total_events,
            statuses,
            decoded_text: decoded_text_parts.join("\n"),
            event_count_by_session,
            text_by_session,
            roles_by_session,
            branch_ids,
        };
        let has_sessions = output.session_ids.len() >= min_sessions;
        let has_required_snippets =
            required_snippets.iter().all(|snippet| output.decoded_text.contains(snippet));
        let terminal_requirement_met =
            !require_terminal_sessions || terminal_session_count >= min_sessions;
        if has_sessions
            && terminal_requirement_met
            && output.total_events > 0
            && has_required_snippets
        {
            return Ok(output);
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for daemon task history; min_sessions={min_sessions}, require_terminal_sessions={require_terminal_sessions}, snippets={required_snippets:?}, last={output:?}"
            );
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
        .with_context(|| {
            format!(
                "requesting task sessions ({})",
                harness.daemon_liveness_summary()
            )
        })?
        .error_for_status()
        .context("task sessions status")?
        .json()
        .await
        .context("parsing task sessions")?;
    Ok(value["sessions"].clone())
}

pub async fn task_status_until(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_status: &str,
) -> Result<Value> {
    let client = http_client()?;
    let deadline = Instant::now() + TASK_HISTORY_OBSERVING_TIMEOUT;
    loop {
        let task: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}",
                harness.daemon_base_url()
            ))
            .send()
            .await
            .with_context(|| format!("requesting task {task_id}"))?
            .error_for_status()
            .with_context(|| format!("task status for {task_id}"))?
            .json()
            .await
            .with_context(|| format!("parsing task {task_id}"))?;
        let observed = task.get("status").and_then(Value::as_str).unwrap_or_default();
        match classify_task_status(observed, expected_status) {
            TaskStatusPoll::Reached => return Ok(task),
            // A final status never changes again: the REST contract says a
            // terminal task "keeps the status it reached"
            // (`specs/REST-Service/API.md:1424`), so polling on
            // would only burn the deadline and then report a timeout instead
            // of the status the run actually produced.
            TaskStatusPoll::UnexpectedFinal => bail!(
                "task {task_id} reached final status {observed:?} while waiting for \
                 {expected_status:?}; evidence={}; last={task}",
                harness.evidence_dir().display()
            ),
            TaskStatusPoll::Pending => {}
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for task {task_id} status {expected_status}; last={task}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub async fn task_diff_files(harness: &ScenarioHarness, task_id: &str) -> Result<Vec<String>> {
    let client = http_client()?;
    let deadline = Instant::now() + TASK_DIFF_TIMEOUT;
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
    let expected_timeline_events = selected_timeline_event_count(parsed, daemon)?;
    ensure!(
        parsed.activity_timeline.event_count == expected_timeline_events,
        "timeline event count should match selected daemon stream history: parsed={}, selected_daemon={}, task_daemon={}, selected_session={:?}",
        parsed.activity_timeline.event_count,
        expected_timeline_events,
        daemon.total_events,
        parsed.panel.selected_session_id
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
    for expected_status in selected_session_statuses(parsed, daemon)? {
        ensure!(
            rendered_statuses.contains(expected_status.as_str()),
            "rendered statuses should include selected daemon status {expected_status}: {:?}",
            rendered_statuses
        );
    }

    let card_kinds = parsed
        .activity_timeline
        .cards
        .iter()
        .map(|card| card.kind.clone())
        .collect::<HashSet<_>>();
    for expected_kind in selected_session_card_kinds(parsed, daemon)? {
        ensure!(
            card_kinds.contains(expected_kind),
            "missing selected-stream card kind {expected_kind:?}: {card_kinds:?}"
        );
    }

    let scenario_snippets = [
        "implementation-review pipeline",
        EXPECTED_FILE,
        "Review approved",
        "Supervisor marked ide-task-single-001",
    ];
    let selected_text = selected_session_text(parsed, daemon)?;
    let selected_snippets = scenario_snippets
        .iter()
        .copied()
        .filter(|snippet| selected_text.contains(snippet))
        .collect::<Vec<_>>();
    if !selected_snippets.is_empty() {
        parsed.activity_timeline.assert_card_sequence(&selected_snippets)?;
    }
    for snippet in scenario_snippets {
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

    // The side panel renders the currently-selected stream in the timeline;
    // cross-stream scenario snippets are asserted against daemon history below
    // and by the dedicated stream-switching scenarios.
    let required_texts: &[&str] = &[];
    let required_texts_lisp = format!(
        "'({})",
        required_texts
            .iter()
            .map(serde_json::to_string)
            .collect::<serde_json::Result<Vec<_>>>()?
            .join(" ")
    );
    let expression = format!(
        r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e--configure)
  (let ((state nil)
        (required-texts {required_texts_lisp})
        (expected-file {file_json}))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id {task_id_json})
          (setq state
                (agent-harbor-e2e--wait-state
                 20.0
                 (lambda (candidate)
                   (and (equal (alist-get 'selectedTaskId candidate) {task_id_json})
                        (equal (alist-get 'focusedStatus candidate) "completed")
                        (> (or (alist-get 'timelineEventCount candidate) 0) 0)
                        (> (or (alist-get 'sseEventCount candidate) 0) 0)
                        (member expected-file
                                (append (alist-get 'modifiedFiles candidate) nil))
                        (member expected-file
                                (append (alist-get 'daemonDiffModifiedFiles candidate) nil))
                        (cl-every
                         (lambda (text)
                           (agent-harbor-e2e--state-has-timeline-text-p candidate text))
                         required-texts)))))
          ;; After the predicate converges, the daemon's diff endpoint may
          ;; still be promoting loop-driver phase-output files (e.g.
          ;; .ah/process-observations.md) from untracked into the git stat
          ;; listing. The convergence snapshot only proves `expected-file`
          ;; has landed; trigger one more refresh so the panel's modified
          ;; files mirror the daemon's settled diff before we emit the
          ;; JSON snapshot the Rust harness asserts against. We deliberately
          ;; re-bind `agent-harbor-sidebar--selected-task-id` first in case
          ;; the refresh resequenced the accordion and reassigned focus.
          (setq agent-harbor-sidebar--selected-task-id {task_id_json})
          (agent-harbor-sidebar-refresh)
          (setq state
                (agent-harbor-e2e--wait-state
                 20.0
                 (lambda (candidate)
                   (and (equal (alist-get 'selectedTaskId candidate) {task_id_json})
                        (member expected-file
                                (append (alist-get 'modifiedFiles candidate) nil))
                        (member expected-file
                                (append (alist-get 'daemonDiffModifiedFiles candidate) nil))))))
          (agent-harbor-e2e-print-json state))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))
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

pub async fn run_emacs_task_state(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_file: &str,
) -> Result<Value> {
    run_emacs_side_panel_state(harness.webui_pid_file(), task_id, expected_file).await
}

pub async fn run_emacs_scenario_surface_state(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_status: &str,
    expected_file: Option<&str>,
    required_texts: &[&str],
) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let required_texts_lisp = format!(
        "'({})",
        required_texts
            .iter()
            .map(serde_json::to_string)
            .collect::<serde_json::Result<Vec<_>>>()?
            .join(" ")
    );
    let expected_file_lisp = match expected_file {
        Some(path) => serde_json::to_string(path)?,
        None => "nil".to_string(),
    };
    let expression = format!(
        r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e--configure)
  (let ((state nil)
        (required-texts {required_texts_lisp})
        (expected-file {expected_file_lisp}))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id {task_id_json})
          (setq state
                (agent-harbor-e2e--wait-state
                 20.0
                 (lambda (candidate)
                   (and (equal (alist-get 'selectedTaskId candidate) {task_id_json})
                        (equal (alist-get 'focusedStatus candidate) {status_json})
                        (> (or (alist-get 'timelineEventCount candidate) 0) 0)
                        (or (not expected-file)
                            (member expected-file
                                    (append (alist-get 'modifiedFiles candidate) nil)))
                        (cl-every
                         (lambda (text)
                           (agent-harbor-e2e--state-has-timeline-text-p candidate text))
                         required-texts)))))
          (agent-harbor-e2e-print-json state))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))
"#,
        task_id_json = serde_json::to_string(task_id)?,
        status_json = serde_json::to_string(expected_status)?,
        expected_file_lisp = expected_file_lisp,
        required_texts_lisp = required_texts_lisp,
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
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Emacs scenario surface batch harness")?;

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

pub async fn run_emacs_stream_states(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_file: &str,
    session_ids: &[String],
) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;
    let session_ids_lisp = format!(
        "'({})",
        session_ids
            .iter()
            .map(serde_json::to_string)
            .collect::<serde_json::Result<Vec<_>>>()?
            .join(" ")
    );

    // 30 s wait budget: with the AgentHarbor executor, the daemon can hold
    // hundreds of accumulated tasks by the time we get here (the spawned
    // sub-task chain plus prior tests under the same daemon process), so a
    // single sidebar refresh costs ~700 ms × N tasks of `/tasks/{id}/sessions`
    // round-trips before SSE for the focused task is even started.  The
    // legacy 15 s budget left too little headroom between SSE subscription
    // and the wait deadline to let historical event replay flush back into
    // emacs's curl stream; 30 s reliably clears that without weakening the
    // convergence predicate.
    let expression = format!(
        r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-wait-single {task_id_json} {file_json} 30.0)
  (agent-harbor-e2e-print-json
   (vconcat
    (mapcar
     (lambda (session-id)
       (agent-harbor-e2e-wait-selected-stream {task_id_json} session-id 15.0))
     {session_ids_lisp}))))
"#,
        task_id_json = serde_json::to_string(task_id)?,
        file_json = serde_json::to_string(expected_file)?,
        session_ids_lisp = session_ids_lisp,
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
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Emacs stream-switching batch harness")?;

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

pub async fn run_emacs_stream_states_after_status(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_status: &str,
    session_ids: &[String],
    session_texts: &[&str],
) -> Result<Value> {
    ensure!(
        session_ids.len() == session_texts.len(),
        "session ids and expected stream texts must have the same length"
    );
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;
    let stream_checks_lisp = format!(
        "'({})",
        session_ids
            .iter()
            .zip(session_texts)
            .map(|(session_id, expected_text)| {
                Ok(format!(
                    "({} . {})",
                    serde_json::to_string(session_id)?,
                    serde_json::to_string(expected_text)?
                ))
            })
            .collect::<serde_json::Result<Vec<_>>>()?
            .join(" ")
    );

    let expression = format!(
        r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e--configure)
  (let ((state nil))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id {task_id_json})
          (setq state
                (agent-harbor-e2e--wait-state
                 20.0
                 (lambda (candidate)
                   (and (equal (alist-get 'selectedTaskId candidate) {task_id_json})
                        (equal (alist-get 'focusedStatus candidate) {status_json})
                        (> (or (alist-get 'timelineEventCount candidate) 0) 0)))))
          (agent-harbor-e2e-print-json
           (vconcat
            (mapcar
             (lambda (stream-check)
               (let ((session-id (car stream-check))
                     (expected-text (cdr stream-check)))
                 (agent-harbor-e2e-wait-selected-stream {task_id_json} session-id 15.0)
                 (agent-harbor-e2e--wait-state
                  20.0
                  (lambda (candidate)
                    (and (equal (alist-get 'selectedTaskId candidate) {task_id_json})
                         (equal (alist-get 'selectedSessionId candidate) session-id)
                         (equal (alist-get 'focusedStatus candidate) {status_json})
                         (> (or (alist-get 'timelineEventCount candidate) 0) 0)
                         (agent-harbor-e2e--state-has-timeline-text-p
                          candidate expected-text))))))
             {stream_checks_lisp}))))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))
"#,
        task_id_json = serde_json::to_string(task_id)?,
        status_json = serde_json::to_string(expected_status)?,
        stream_checks_lisp = stream_checks_lisp,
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
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Emacs stream status batch harness")?;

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
    run_neovim_task_state(
        webui_pid_file,
        evidence_dir,
        task_id,
        expected_file,
        &[],
        "page-object-neovim.lua",
    )
    .await
}

pub async fn run_neovim_task_state_for_harness(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_file: &str,
    required_texts: &[&str],
) -> Result<Value> {
    run_neovim_task_state(
        harness.webui_pid_file(),
        harness.evidence_dir(),
        task_id,
        expected_file,
        required_texts,
        "page-object-neovim-generic.lua",
    )
    .await
}

pub async fn run_neovim_scenario_surface_state(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_status: &str,
    expected_file: Option<&str>,
    required_texts: &[&str],
) -> Result<Value> {
    let required_texts_lua = lua_string_array(required_texts)?;
    let expected_file_lua = match expected_file {
        Some(path) => serde_json::to_string(path)?,
        None => "nil".to_string(),
    };
    let lua_source = format!(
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
    history_limit = 300,
    mode = "split",
  }},
}})

vim.cmd("AgentHarbor")

local task_id = {task_id_json}
local expected_status = {status_json}
local expected_file = {expected_file_lua}
local required_texts = {required_texts_lua}
local panel = require("agent-harbor.panel")
panel.select_task(task_id)
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
local test = require("agent-harbor.test")
local state = nil
local next_refresh_ms = 0

local function has_file(files)
  if expected_file == nil then
    return true
  end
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

local function has_required_text(cards)
  for _, text in ipairs(required_texts) do
    if not has_text(cards, text) then
      return false
    end
  end
  return true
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
    and state.focusedStatus == expected_status
    and (state.timelineEventCount or 0) > 0
    and (has_file(state.modifiedFiles) or has_file(state.daemonDiffModifiedFiles))
    and has_required_text(state.timelineCards)
end, 100)
if not reached then
  error("timed out after {panel_convergence_timeout_ms} ms waiting for Neovim scenario surface state: " .. vim.json.encode(state or {{}}))
end

-- Post-convergence stabilisation loop: keep refreshing until the
-- panel's timelineEventCount stops growing for 5 consecutive 100ms
-- ticks.  See the equivalent block in `run_neovim_task_state` for
-- the full rationale (race window between lua's last refresh and
-- the Rust harness's `all_task_history` re-query of the same daemon
-- endpoint).
local last_count = state.timelineEventCount or 0
local stable_ticks = 0
local stabilise_deadline = vim.uv.now() + 5000
while stable_ticks < 5 and vim.uv.now() < stabilise_deadline do
  vim.wait(100, function() return false end, 100)
  panel.refresh()
  state = test.side_panel_state()
  local current = state.timelineEventCount or 0
  if current == last_count then
    stable_ticks = stable_ticks + 1
  else
    stable_ticks = 0
    last_count = current
  end
end
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
        task_id_json = serde_json::to_string(task_id)?,
        status_json = serde_json::to_string(expected_status)?,
        expected_file_lua = expected_file_lua,
        required_texts_lua = required_texts_lua,
        panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
    );

    run_neovim_json(
        harness.webui_pid_file(),
        harness.evidence_dir(),
        &lua_source,
        "page-object-neovim-scenario-surface.lua",
    )
    .await
}

async fn run_neovim_task_state(
    webui_pid_file: &Path,
    evidence_dir: &Path,
    task_id: &str,
    expected_file: &str,
    required_texts: &[&str],
    script_name: &str,
) -> Result<Value> {
    let required_texts_lua = lua_string_array(required_texts)?;
    let progress_path = evidence_dir.join(format!("{script_name}.progress.jsonl"));
    let progress_path_json = serde_json::to_string(&progress_path)?;
    let lua_source = format!(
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
}})

vim.cmd("AgentHarbor")

local task_id = {task_id_json}
local expected_file = {file_json}
local required_texts = {required_texts_lua}
local progress_path = {progress_path_json}
local function progress_mark(label)
  local fp = io.open(progress_path, "a")
  if fp then
    fp:write(vim.json.encode({{ label = label, ms = vim.uv.now() }}))
    fp:write("\n")
    fp:close()
  end
end
progress_mark("post-cmd-AgentHarbor")
local panel = require("agent-harbor.panel")
progress_mark("pre-select-task")
panel.select_task(task_id)
progress_mark("post-select-task")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
progress_mark("pre-wait-loop")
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

local function has_required_text(cards)
  for _, text in ipairs(required_texts) do
    if not has_text(cards, text) then
      return false
    end
  end
  return true
end

-- Diagnostic: dump partial state to a progress jsonl on every refresh so a
-- harness-level kill (outer 120s timeout) leaves enough breadcrumbs to
-- diagnose which predicate of the compound assertion stayed false.
local function dump_progress(label, st)
  local snapshot = {{
    label = label,
    ms = vim.uv.now(),
    daemonState = st.daemon and st.daemon.state or nil,
    selectedTaskId = st.selectedTaskId,
    focusedStatus = st.focusedStatus,
    timelineEventCount = st.timelineEventCount,
    daemonDiffOk = st.daemonDiff and st.daemonDiff.ok or nil,
    daemonDiffFiles = st.daemonDiffModifiedFiles,
    modifiedFiles = st.modifiedFiles,
    timelineCardCount = st.timelineCards and #st.timelineCards or 0,
    timelineCardSamples = (function()
      local out = {{}}
      for _, card in ipairs(st.timelineCards or {{}}) do
        table.insert(out, {{
          eventType = card.eventType,
          text = tostring(card.text or ""):sub(1, 200),
        }})
      end
      return out
    end)(),
    panelLastError = st.panel and st.panel.error or nil,
  }}
  local fp = io.open(progress_path, "a")
  if fp then
    fp:write(vim.json.encode(snapshot))
    fp:write("\n")
    fp:close()
  end
end

local reached = vim.wait({panel_convergence_timeout_ms}, function()
  local now = vim.uv.now()
  if now >= next_refresh_ms then
    panel.refresh()
    next_refresh_ms = now + 200
  end
  state = test.side_panel_state()
  dump_progress("tick", state)
  return state.daemon.state == "connected"
    and state.selectedTaskId == task_id
    and state.focusedStatus == "completed"
    and (state.timelineEventCount or 0) > 0
    and state.daemonDiff
    and state.daemonDiff.ok == true
    and (has_file(state.daemonDiffModifiedFiles) or has_file(state.modifiedFiles))
    and has_required_text(state.timelineCards)
end, 100)
if not reached then
  error("timed out after {panel_convergence_timeout_ms} ms waiting for Neovim side panel state: " .. vim.json.encode(state or {{}}))
end

-- Post-convergence stabilisation: the daemon keeps emitting cleanup
-- events for ~hundreds of ms after the parent task hits "completed"
-- (the final supervisor session ending, the loop driver's terminal
-- [SESSION] Ended markers, etc.).  Keep refreshing until
-- `timelineEventCount` stops growing for 5 consecutive 100ms ticks
-- (~500ms quiescent window).  This guarantees the snapshot we hand
-- back to the Rust harness reflects the same terminal daemon state
-- the harness will re-query in `all_task_history`, avoiding the
-- parsed-vs-daemon event-count race in `assert_page_objects_match_daemon`.
-- The outer task's `focusedStatus` is owned by the manager session
-- (panel.lua deliberately does not unwrap sub_agent envelopes for
-- event_status), so refreshing post-convergence cannot flip the
-- parent's "completed" back; only stale counts/fan-out events get
-- freshened.
local last_count = state.timelineEventCount or 0
local stable_ticks = 0
local stabilise_deadline = vim.uv.now() + 5000
while stable_ticks < 5 and vim.uv.now() < stabilise_deadline do
  vim.wait(100, function() return false end, 100)
  panel.refresh()
  state = test.side_panel_state()
  local current = state.timelineEventCount or 0
  if current == last_count then
    stable_ticks = stable_ticks + 1
  else
    stable_ticks = 0
    last_count = current
  end
end
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
        task_id_json = serde_json::to_string(task_id)?,
        file_json = serde_json::to_string(expected_file)?,
        required_texts_lua = required_texts_lua,
        panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
    );

    run_neovim_json(webui_pid_file, evidence_dir, &lua_source, script_name).await
}

pub async fn run_neovim_stream_states(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_file: &str,
    session_ids: &[String],
) -> Result<Value> {
    let session_ids_lua = lua_string_array_from_strings(session_ids)?;
    let lua_source = format!(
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
}})

vim.cmd("AgentHarbor")

local task_id = {task_id_json}
local expected_file = {file_json}
local stream_ids = {session_ids_lua}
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
    and state.daemonDiff
    and state.daemonDiff.ok == true
    and (has_file(state.daemonDiffModifiedFiles) or has_file(state.modifiedFiles))
end, 100)
if not reached then
  error("timed out after {panel_convergence_timeout_ms} ms waiting for Neovim stream state: " .. vim.json.encode(state or {{}}))
end

local states = {{}}
for _, session_id in ipairs(stream_ids) do
  panel.select_stream(session_id)
  -- panel.select_stream only re-renders from cached state; the selected
  -- stream's history may still be loading asynchronously (panel.refresh is
  -- non-blocking), so timelineEventCount can read 0 immediately after the
  -- switch. Pump the loop and refresh until this stream's event count settles
  -- (non-zero, stable for a few ticks) before sampling, otherwise we capture a
  -- partially-loaded timeline.
  local last_count, stable = -1, 0
  vim.wait(15000, function()
    panel.refresh()
    local sampled = test.side_panel_state()
    local count = sampled.timelineEventCount or 0
    if count > 0 and count == last_count then
      stable = stable + 1
    else
      stable = 0
      last_count = count
    end
    return stable >= 5
  end, 100)
  table.insert(states, test.side_panel_state())
end
print("AH_JSON_BEGIN")
print(vim.json.encode(states))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
        task_id_json = serde_json::to_string(task_id)?,
        file_json = serde_json::to_string(expected_file)?,
        session_ids_lua = session_ids_lua,
        panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
    );

    run_neovim_json(
        harness.webui_pid_file(),
        harness.evidence_dir(),
        &lua_source,
        "page-object-neovim-stream-switching.lua",
    )
    .await
}

pub async fn run_neovim_stream_states_after_status(
    harness: &ScenarioHarness,
    task_id: &str,
    expected_status: &str,
    session_ids: &[String],
) -> Result<Value> {
    let session_ids_lua = lua_string_array_from_strings(session_ids)?;
    let lua_source = format!(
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
    history_limit = 300,
    mode = "split",
  }},
}})

vim.cmd("AgentHarbor")

local task_id = {task_id_json}
local expected_status = {status_json}
local stream_ids = {session_ids_lua}
local panel = require("agent-harbor.panel")
panel.select_task(task_id)
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
local test = require("agent-harbor.test")
local state = nil
local next_refresh_ms = 0

local reached = vim.wait({panel_convergence_timeout_ms}, function()
  local now = vim.uv.now()
  if now >= next_refresh_ms then
    panel.refresh()
    next_refresh_ms = now + 200
  end
  state = test.side_panel_state()
  return state.daemon.state == "connected"
    and state.selectedTaskId == task_id
    and state.focusedStatus == expected_status
    and (state.timelineEventCount or 0) > 0
end, 100)
if not reached then
  error("timed out after {panel_convergence_timeout_ms} ms waiting for Neovim stream status state: " .. vim.json.encode(state or {{}}))
end

local states = {{}}
for _, session_id in ipairs(stream_ids) do
  panel.select_stream(session_id)
  -- panel.select_stream only re-renders from cached state; the selected
  -- stream's history may still be loading asynchronously (panel.refresh is
  -- non-blocking), so timelineEventCount can read 0 immediately after the
  -- switch. Pump the loop and refresh until this stream's event count settles
  -- (non-zero, stable for a few ticks) before sampling, otherwise we capture a
  -- partially-loaded timeline.
  local last_count, stable = -1, 0
  vim.wait(15000, function()
    panel.refresh()
    local sampled = test.side_panel_state()
    local count = sampled.timelineEventCount or 0
    if count > 0 and count == last_count then
      stable = stable + 1
    else
      stable = 0
      last_count = count
    end
    return stable >= 5
  end, 100)
  table.insert(states, test.side_panel_state())
end
print("AH_JSON_BEGIN")
print(vim.json.encode(states))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
        task_id_json = serde_json::to_string(task_id)?,
        status_json = serde_json::to_string(expected_status)?,
        session_ids_lua = session_ids_lua,
        panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
    );

    run_neovim_json(
        harness.webui_pid_file(),
        harness.evidence_dir(),
        &lua_source,
        "page-object-neovim-stream-status.lua",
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
                "Neovim timed out after {:?}; killed process; log: {} ({} bytes){}{}",
                NEOVIM_HARNESS_TIMEOUT,
                log.display(),
                std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0),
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
    let end = normalized[start..]
        .find(JSON_END)
        .or_else(|| normalized[start..].find(JSON_END.trim_start()))
        .context("missing AH_JSON_END marker")?
        + start;
    serde_json::from_str(&normalized[start..end]).context("parsing marked JSON payload")
}

fn lua_string_array(values: &[&str]) -> Result<String> {
    Ok(format!(
        "{{{}}}",
        values
            .iter()
            .map(serde_json::to_string)
            .collect::<serde_json::Result<Vec<_>>>()?
            .join(", ")
    ))
}

fn lua_string_array_from_strings(values: &[String]) -> Result<String> {
    Ok(format!(
        "{{{}}}",
        values
            .iter()
            .map(serde_json::to_string)
            .collect::<serde_json::Result<Vec<_>>>()?
            .join(", ")
    ))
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

fn install_feedback_gate_script(workspace: &str) -> Result<()> {
    let feedback_dir = Path::new(workspace).join(".ah").join("feedback");
    std::fs::create_dir_all(&feedback_dir)
        .with_context(|| format!("creating {}", feedback_dir.display()))?;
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
    )
    .with_context(|| format!("writing feedback gate script in {}", feedback_dir.display()))?;
    Ok(())
}

fn git(workspace: &Path, args: &[&str]) -> Result<()> {
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(workspace)
        .reliable_output()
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

fn branch_ids_from_sessions(sessions: &Value) -> HashSet<&str> {
    sessions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| {
            session["agentharborfsBranchId"]
                .as_str()
                .or_else(|| session["agentharborfs_branch_id"].as_str())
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

fn effective_session_event(event: &Value) -> Cow<'_, Value> {
    if event["type"].as_str() == Some("sub_agent") {
        if let Some(inner) = decode_inner_event(event) {
            return Cow::Owned(inner);
        }
    }
    Cow::Borrowed(event)
}

fn decode_inner_event(event: &Value) -> Option<Value> {
    let raw = event.get("innerEvent").or_else(|| event.get("inner_event"))?;
    let json = match raw {
        Value::String(text) => text.clone(),
        Value::Array(items) => bytes_to_string(items)?,
        _ => return None,
    };
    serde_json::from_str(&json).ok()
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
