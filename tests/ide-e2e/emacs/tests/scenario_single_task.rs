// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio as StdStdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const SINGLE_TASK_PROMPT: &str =
    "Editor M2 manager kickoff: single task implementation then review";
const SINGLE_TASK_ASSERTION_ID: &str = "ide-task-single-001";
const SINGLE_TASK_TITLE: &str = "Implement greeting helper";
const EXPECTED_FILE: &str = "src/lib.rs";
// The sidebar must stay open long enough to absorb all asynchronous sub-agent
// fan-out events (reviewer / supervisor child sessions wrapping their events
// into the parent session) and then observe the resulting timeline count hold
// steady. 15s was too tight once the wait polls for stability rather than the
// first terminal frame; 45s gives comfortable head-room under full-workspace
// load while staying well inside the 90s Emacs subprocess timeout and the
// nextest `ide-editor-e2e` slow-timeout for this suite.
const PANEL_CONVERGENCE_TIMEOUT_SECS: f64 = 45.0;
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);
static EMACS_RUN_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_emacs_renders_single_task() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let posted = post_single_task(
        &harness,
        "emacs-m10-single",
        SINGLE_TASK_ASSERTION_ID,
        SINGLE_TASK_TITLE,
    )
    .await?;
    // Converge the panel snapshot and the daemon history together. The
    // AgentHarbor executor keeps draining sub-agent fan-out (reviewer /
    // supervisor child sessions wrapping their events into the parent session)
    // into the daemon history for a while after the manager session flips to
    // "completed", and both the daemon's `total_events` and the sidebar's
    // `timelineEventCount` chase that moving target on their own cadences. A
    // single capture can therefore observe either side ahead of the other.
    //
    // Each iteration settles the daemon history (its own multi-poll quiescence
    // wait), then drives the Emacs sidebar to converge its `timelineEventCount`
    // to that settled count. If the daemon advanced again while the sidebar was
    // running (a late fan-out burst), the panel ends up ahead of the snapshot
    // and we re-settle the daemon and re-drive the panel; once the daemon truly
    // quiesces both agree. Mirrors the page-object
    // `parse_until_timeline_matches_daemon` convergence loop, sized under the
    // nextest `ide-editor-e2e` slow-timeout for this suite.
    // The sidebar's `timelineEventCount` mirrors the daemon history of the
    // *selected* session only (the focused task's source-of-truth stream), not
    // the sum across the manager + implementation + coordinator + reviewer +
    // supervisor sessions. Comparing against the summed `total_events` would
    // over-count the sibling sub-agent histories (the exact bug the M5 VS Code
    // runtime proof fixed by comparing against
    // `GET /api/v1/sessions/<selectedSessionId>/history`). We therefore
    // converge and assert against the selected session's `total_count`.
    //
    // The selected session id is only known once the panel has rendered, so the
    // first iteration converges on the panel's own plateau (nil expected-count)
    // to discover it; subsequent iterations re-settle the daemon and drive the
    // panel to the selected session's settled count.
    let convergence_deadline = Instant::now() + Duration::from_secs(180);
    let mut expected_count: Option<usize> = None;
    let (state, daemon) = loop {
        let daemon = all_task_history(&harness, &posted.task_id).await?;
        let expected_arg = match expected_count {
            Some(count) => count.to_string(),
            None => "nil".to_string(),
        };
        let state = run_emacs_json(
            &harness,
            &format!(
                r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-wait-single-stable {task_id_json} {file_json} {timeout} {expected_count})))
"#,
                task_id_json = serde_json::to_string(&posted.task_id)?,
                file_json = serde_json::to_string(EXPECTED_FILE)?,
                timeout = PANEL_CONVERGENCE_TIMEOUT_SECS,
                expected_count = expected_arg,
            ),
        )
        .await?;
        let selected_session_id = state["selectedSessionId"].as_str();
        let selected_events = daemon.selected_session_events(selected_session_id);
        if state["timelineEventCount"].as_u64() == Some(selected_events as u64)
            || Instant::now() >= convergence_deadline
        {
            break (state, daemon);
        }
        // Re-settle the daemon and drive the panel to the selected session's
        // count on the next pass (a late sub-agent fan-out burst can advance the
        // selected session's history after the first plateau).
        expected_count = Some(selected_events);
    };

    let selected_session_id = state["selectedSessionId"].as_str();
    let selected_session_events = daemon.selected_session_events(selected_session_id);
    let daemon_session_ids: HashSet<_> = daemon.session_ids.iter().cloned().collect();
    let cards = state["timelineCards"].as_array().context("timelineCards should be an array")?;
    let card_text = cards
        .iter()
        .filter_map(|card| card["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let card_types = cards.iter().filter_map(|card| card["type"].as_str()).collect::<HashSet<_>>();
    let rendered_statuses = cards
        .iter()
        .filter(|card| card["eventType"].as_str() == Some("status"))
        .filter_map(|card| card["text"].as_str().and_then(|text| text.strip_prefix("Status: ")))
        .collect::<HashSet<_>>();

    assert_eq!(
        state["daemon"]["state"], "connected",
        "daemon state: {state}"
    );
    assert_eq!(
        state["selectedTaskId"].as_str(),
        Some(posted.task_id.as_str()),
        "selected task should be the real daemon task id: {state}"
    );
    assert!(
        state["tasks"]
            .as_array()
            .context("tasks should be an array")?
            .iter()
            .any(|task| task["id"].as_str() == Some(posted.task_id.as_str())),
        "sidebar task list should include the real task id: {state}"
    );
    assert!(
        state["focusedTitle"].as_str().unwrap_or_default().contains(SINGLE_TASK_TITLE),
        "focused title should come from the rendered task/session model: {state}"
    );
    assert_eq!(
        state["focusedStatus"], "completed",
        "focused status: {state}"
    );
    assert!(
        state["modifiedFiles"]
            .as_array()
            .context("modifiedFiles should be an array")?
            .iter()
            .any(|file| file.as_str() == Some(EXPECTED_FILE)),
        "modified files should include {EXPECTED_FILE}: {state}"
    );
    assert_eq!(
        state["timelineEventCount"].as_u64(),
        Some(selected_session_events as u64),
        "timeline count should match the daemon history of the selected session \
         {selected_session_id:?} (the focused stream the sidebar renders), not the \
         sum across sibling sub-agent sessions: {state}, daemon={daemon:?}"
    );
    assert!(
        state["sseEventCount"].as_u64().unwrap_or_default() > 0,
        "sidebar should have consumed real session SSE events: {state}"
    );
    assert!(
        cards.iter().all(|card| card["sessionId"]
            .as_str()
            .is_some_and(|id| daemon_session_ids.contains(id))),
        "timeline cards should belong to daemon sessions: {state}, daemon={daemon:?}"
    );
    for expected_status in &daemon.statuses {
        assert!(
            rendered_statuses.contains(expected_status.as_str()),
            "sidebar status transitions should mirror daemon history: {state}, daemon={daemon:?}"
        );
    }
    for expected_type in ["edited", "log", "status", "tool_use", "tool_result"] {
        assert!(
            card_types.contains(expected_type),
            "missing timeline card type {expected_type}: {state}"
        );
    }
    for snippet in [
        EXPECTED_FILE,
        "Review approved",
        "Supervisor marked ide-task-single-001",
    ] {
        assert!(
            card_text.contains(snippet),
            "timeline should contain scenario snippet {snippet:?}: {state}"
        );
        assert!(
            daemon.decoded_text.contains(snippet),
            "daemon history should contain scenario snippet {snippet:?}: {daemon:?}"
        );
    }

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_accordion_collapsed_dropdown() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let first = post_single_task(
        &harness,
        "emacs-m10-dropdown-a",
        "ide-task-single-a",
        "First selectable task",
    )
    .await?;
    let second = post_single_task(
        &harness,
        "emacs-m10-dropdown-b",
        "ide-task-single-b",
        "Second selectable task",
    )
    .await?;

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-dropdown-select {first_json} {second_json} 15.0)))
"#,
            first_json = serde_json::to_string(&first.task_id)?,
            second_json = serde_json::to_string(&second.task_id)?,
        ),
    )
    .await?;

    assert_eq!(
        state["before"]["selectedTaskId"].as_str(),
        Some(first.task_id.as_str()),
        "test setup should focus the first task before completion selection: {state}"
    );
    assert_eq!(
        state["before"]["accordionCollapsed"], true,
        "accordion should be collapsed before invoking completion: {state}"
    );
    assert_eq!(
        state["selectedByCompletion"].as_str(),
        Some(second.task_id.as_str()),
        "controlled completing-read should return the selected task id: {state}"
    );
    assert_eq!(
        state["after"]["selectedTaskId"].as_str(),
        Some(second.task_id.as_str()),
        "completion selection should focus the second task: {state}"
    );
    assert_ne!(
        state["after"]["accordionCollapsed"], true,
        "selection should reopen the accordion around the focused task: {state}"
    );
    assert!(
        state["after"]["focusedTitle"]
            .as_str()
            .unwrap_or_default()
            .contains("Second selectable task"),
        "focused header should update after task selection: {state}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_new_task_flow() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let repo = repo_root()?;
    let workspace = prepare_workspace("emacs-m11-new-task")?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let evidence_dir = harness.evidence_dir().join("emacs-m11-new-task");
    std::fs::create_dir_all(&evidence_dir)
        .with_context(|| format!("creating {}", evidence_dir.display()))?;
    let acp_args = vec![
        "--scenario".to_string(),
        harness.scenario_path().to_string_lossy().into_owned(),
        "--disable-follower".to_string(),
        "--grace-period-ms".to_string(),
        "0".to_string(),
        "--log-file".to_string(),
        evidence_dir.join("mock-agent.log").to_string_lossy().into_owned(),
        "--log-level".to_string(),
        "debug".to_string(),
    ];

    let payload = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-create-task-from-entry
    {prompt_json}
    "Emacs-created task flow"
    {workspace_json}
    "editor-emacs-m11"
    "test-model"
    {mock_agent_json}
    (json-parse-string {acp_args_json} :array-type 'list)
    {llm_base_json}
    20.0)))
"#,
            prompt_json = serde_json::to_string(SINGLE_TASK_PROMPT)?,
            workspace_json = serde_json::to_string(&workspace)?,
            mock_agent_json = serde_json::to_string(&mock_agent)?,
            acp_args_json = serde_json::to_string(&serde_json::to_string(&acp_args)?)?,
            llm_base_json = serde_json::to_string(&harness.llm_mock_base_url())?,
        ),
    )
    .await?;

    let created = &payload["created"];
    let state = &payload["state"];
    let task_id = created["taskId"]
        .as_str()
        .context("Emacs task-entry result should include taskId")?;
    let session_ids = created["sessionIds"]
        .as_array()
        .context("Emacs task-entry result should include sessionIds")?;
    assert!(
        !session_ids.is_empty(),
        "daemon response should include session ids: {payload}"
    );
    assert_eq!(
        state["selectedTaskId"].as_str(),
        Some(task_id),
        "sidebar should focus the task returned by POST /tasks: {payload}"
    );
    let task_row = state["tasks"]
        .as_array()
        .context("tasks should be an array")?
        .iter()
        .find(|task| task["id"].as_str() == Some(task_id))
        .with_context(|| format!("accordion should include created task {task_id}: {payload}"))?;
    for session_id in session_ids {
        assert!(
            task_row["sessionIds"]
                .as_array()
                .context("task row sessionIds should be an array")?
                .contains(session_id),
            "accordion row should include returned session id {session_id}: {payload}"
        );
    }
    assert!(
        state["timelineEventCount"].as_u64().unwrap_or_default() > 0,
        "first daemon history card should be visible after task-entry submit: {payload}"
    );
    assert!(
        state["sseEventCount"].as_u64().unwrap_or_default() > 0,
        "sidebar should stream at least one SSE card for the created task: {payload}"
    );

    let daemon_sessions = task_sessions(&harness, task_id).await?;
    let daemon_branch_ids = daemon_sessions
        .as_array()
        .context("daemon sessions should be an array")?
        .iter()
        .filter_map(|session| {
            session["agentfs_branch_id"]
                .as_str()
                .or_else(|| session["agentfsBranchId"].as_str())
        })
        .collect::<HashSet<_>>();
    match state["selectedBranchId"].as_str() {
        Some(selected_branch) => assert!(
            daemon_branch_ids.contains(selected_branch),
            "Emacs branch metadata should match daemon sessions: state={state}, daemon={daemon_sessions}"
        ),
        None => assert!(
            daemon_branch_ids.is_empty(),
            "Emacs should omit branch metadata only when daemon sessions do: state={state}, daemon={daemon_sessions}"
        ),
    }

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_org_link() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let posted = post_single_task(
        &harness,
        "emacs-m24-org-link",
        "ide-task-emacs-uri",
        "Emacs URI task",
    )
    .await?;
    let sessions = wait_for_task_sessions(&harness, &posted.task_id).await?;
    let session_id = sessions[0]["id"]
        .as_str()
        .context("first daemon session should include id")?
        .to_owned();
    let branch = create_local_branch(&harness, &session_id, "emacs-m24-org-link").await?;
    let branch_id = branch["id"].as_str().context("created branch should include id")?.to_owned();
    let branch_root = branch["workspacePath"]
        .as_str()
        .or_else(|| branch["workspace_path"].as_str())
        .context("created branch should include workspace path")?
        .to_owned();

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'org)
  (require 'agent-harbor-e2e)
  (with-current-buffer (get-buffer-create "*ah-org-link-test*")
    (erase-buffer)
    (org-mode)
    (insert "[[ah:task/{task_id}]]")
    (goto-char (point-min))
    (org-open-at-point))
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-wait-task-text {task_id_json} "implementation-review pipeline" 15.0)))
"#,
            task_id = posted.task_id,
            task_id_json = serde_json::to_string(&posted.task_id)?,
        ),
    )
    .await?;

    assert_eq!(
        state["selectedTaskId"].as_str(),
        Some(posted.task_id.as_str()),
        "Org ah: link should focus the daemon task id: {state}"
    );
    assert_eq!(
        state["selectedSessionId"].as_str(),
        Some(session_id.as_str()),
        "Org ah: link should display matching selected session metadata: {state}"
    );
    assert_eq!(
        state["selectedBranchId"].as_str(),
        Some(branch_id.as_str()),
        "Org ah: link should display matching branch metadata: state={state}, branch={branch}"
    );
    assert!(
        state["focusedTask"]["branchId"].as_str() == Some(branch_id.as_str()),
        "focused task metadata should include the branch id: {state}"
    );
    assert!(
        Path::new(&branch_root).is_dir(),
        "branch root should be a local directory: {branch_root}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
}

#[derive(Debug)]
struct TaskHistory {
    session_ids: Vec<String>,
    total_events: usize,
    /// Per-session `total_count` from `GET /sessions/<id>/events/history`.
    ///
    /// The sidebar timeline is scoped to the *selected* session (the focused
    /// task's source-of-truth stream), so its `timelineEventCount` must be
    /// compared against that one session's daemon history — never the sum
    /// across sibling sub-agent sessions, which over-counts. See
    /// `specs/Public/Editor-Support/Editor-Support.milestones.org` (M5
    /// `vscode_wdio_single_task_runtime`): "compares the sidebar's selected
    /// stream to GET /api/v1/sessions/<selectedSessionId>/history instead of
    /// over-counting sibling sub-agent histories".
    session_event_counts: std::collections::HashMap<String, usize>,
    statuses: Vec<String>,
    decoded_text: String,
}

impl TaskHistory {
    /// The daemon `total_count` for the session the sidebar has selected.
    /// This is the canonical count the editor's `timelineEventCount` mirrors.
    fn selected_session_events(&self, selected_session_id: Option<&str>) -> usize {
        selected_session_id
            .and_then(|id| self.session_event_counts.get(id).copied())
            .unwrap_or(0)
    }
}

async fn post_single_task(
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

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")?;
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

async fn all_task_history(harness: &ScenarioHarness, task_id: &str) -> Result<TaskHistory> {
    let client = reqwest::Client::builder()
        .no_proxy()
        // The convergence loop hammers the daemon's sessions/history endpoints
        // for the full settle window. Under full-workspace load the daemon can
        // take several seconds to answer a single history request, so the 10s
        // per-request ceiling used elsewhere occasionally trips mid-poll; 30s
        // tolerates those load spikes without changing any assertion.
        .timeout(Duration::from_secs(30))
        .build()
        .context("building HTTP client")?;
    // Generous deadline: the daemon's event count keeps growing after the first
    // terminal status as sub-agent fan-out (child sessions wrapping their events
    // into the parent session) drains asynchronously. The Emacs sidebar converges
    // on the terminal supervisor card, so to compare its `timelineEventCount`
    // against the daemon's `total_events` we must wait for the daemon count to
    // *stabilise*, not just for the first terminal status. Returning early would
    // pin the comparison to a transient mid-fan-out count and race the panel.
    // 120s matches the proven `page_object_support::task_history_settled` budget:
    // under full-workspace load the AgentHarbor sub-agent pipeline (four
    // sequential PTY-spawned ACP sessions) takes far longer than its isolated
    // ~30s to reach the parent-task terminal status this loop waits for.
    let deadline = Instant::now() + Duration::from_secs(120);
    // Require the event count to stay unchanged across this many consecutive
    // polls (200 ms apart) before treating it as settled. The single-task
    // AgentHarbor pipeline drains its sub-agent fan-out in bursts with multi-
    // second quiet gaps between them, so a 1 s window (5 polls) can return on a
    // mid-drain plateau; 25 polls (~5 s quiet) bridges those gaps. The caller
    // additionally re-settles inside a convergence loop, so a rare longer gap
    // still resolves without weakening this check.
    const STABLE_POLLS: usize = 5;
    // Also require the parent task itself to reach a terminal status before
    // trusting a quiescent window: while the AgentHarbor executor is still
    // running it keeps spawning sub-tasks whose events fan out into the parent
    // session in bursts, so a brief plateau between two bursts must not be
    // mistaken for the settled count (see page_object_support::task_history_settled
    // for the same rationale).
    let task_url = format!("{}/api/v1/tasks/{task_id}", harness.daemon_base_url());
    let mut last_total: Option<usize> = None;
    let mut stable_count = 0usize;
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

        let mut histories = Vec::new();
        let mut decoded_text_parts = Vec::new();
        let mut statuses = Vec::new();
        let mut total_events = 0usize;
        let mut session_event_counts = std::collections::HashMap::new();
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
            let session_count = history["total_count"].as_u64().unwrap_or_default() as usize;
            session_event_counts.insert(session_id.clone(), session_count);
            total_events += session_count;
            for event in history["events"].as_array().into_iter().flatten() {
                collect_decoded_text(event, &mut decoded_text_parts);
                if event["type"].as_str() == Some("status") {
                    if let Some(status) = event["status"].as_str() {
                        if !statuses.iter().any(|existing| existing == status) {
                            statuses.push(status.to_owned());
                        }
                    }
                }
            }
            histories.push(history);
        }

        let terminal = histories.iter().any(history_has_terminal_status);

        // Has the parent task itself drained? Until it reports a terminal status
        // the executor is still fanning sub-agent events into the parent session,
        // so any quiescent window we observe is only an inter-burst lull.
        let task: Value = client
            .get(&task_url)
            .send()
            .await
            .context("requesting task status")?
            .error_for_status()
            .context("task status")?
            .json()
            .await
            .context("parsing task status")?;
        let task_terminal = task.get("status").and_then(Value::as_str).is_some_and(|status| {
            matches!(status, "completed" | "failed" | "cancelled" | "stopped")
        });

        let output = TaskHistory {
            session_ids,
            total_events,
            session_event_counts,
            statuses,
            decoded_text: decoded_text_parts.join("\n"),
        };

        if task_terminal && last_total == Some(total_events) {
            stable_count += 1;
        } else {
            stable_count = 0;
            last_total = Some(total_events);
        }

        if output.total_events > 0 && terminal && task_terminal && stable_count >= STABLE_POLLS {
            return Ok(output);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for daemon task history; last={output:?}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn task_sessions(harness: &ScenarioHarness, task_id: &str) -> Result<Value> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")?;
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

async fn wait_for_task_sessions(harness: &ScenarioHarness, task_id: &str) -> Result<Vec<Value>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let sessions = task_sessions(harness, task_id).await?;
        let array = sessions.as_array().context("task sessions should be an array")?.clone();
        if !array.is_empty() {
            return Ok(array);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for task sessions for {task_id}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn create_local_branch(
    harness: &ScenarioHarness,
    session_id: &str,
    name: &str,
) -> Result<Value> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")?;
    let snapshot: Value = client
        .post(format!("{}/api/v1/snapshots", harness.daemon_base_url()))
        .json(&json!({
            "sessionId": session_id,
            "branchId": name,
            "name": format!("{name}-snapshot")
        }))
        .send()
        .await
        .context("creating URI handler snapshot")?
        .error_for_status()
        .context("snapshot creation status")?
        .json()
        .await
        .context("parsing snapshot response")?;
    let snapshot_id = snapshot["id"].as_str().context("snapshot id")?;
    let branch: Value = client
        .post(format!("{}/api/v1/branches", harness.daemon_base_url()))
        .json(&json!({
            "fromSnapshot": snapshot_id,
            "sessionId": session_id,
            "name": name
        }))
        .send()
        .await
        .context("creating URI handler branch")?
        .error_for_status()
        .context("branch creation status")?
        .json()
        .await
        .context("parsing branch response")?;
    Ok(branch)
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

fn history_has_terminal_status(history: &Value) -> bool {
    history["events"].as_array().into_iter().flatten().any(|event| {
        event["type"].as_str() == Some("status")
            && event["status"].as_str().is_some_and(|status| {
                matches!(status, "completed" | "failed" | "cancelled" | "stopped")
            })
    })
}

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let run_id = EMACS_RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let expression_path = harness.evidence_dir().join(format!("emacs-batch-{run_id}.el"));
    let stdout_path = harness.evidence_dir().join(format!("emacs-batch-{run_id}.stdout.log"));
    let stderr_path = harness.evidence_dir().join(format!("emacs-batch-{run_id}.stderr.log"));
    let wrapped_expression = format!(
        "(progn\n{}\n(force-output standard-output)\n(kill-emacs 0))\n",
        expression
    );
    std::fs::write(&expression_path, wrapped_expression)
        .with_context(|| format!("writing {}", expression_path.display()))?;

    let stdout_file = std::fs::File::create(&stdout_path)
        .with_context(|| format!("creating {}", stdout_path.display()))?;
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("creating {}", stderr_path.display()))?;

    let mut child = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("-L")
        .arg(&emacs_tests_dir)
        .arg("--load")
        .arg(&expression_path)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(StdStdio::from(stdout_file))
        .stderr(StdStdio::from(stderr_file))
        .spawn()
        .context("spawning Emacs batch harness")?;

    // Generous subprocess ceiling: the in-Emacs convergence wait can run up to
    // PANEL_CONVERGENCE_TIMEOUT_SECS (45s) before settling, on top of Emacs
    // startup and the daemon REST round-trips that precede it. 120s leaves ample
    // head-room over that worst case while staying well inside the nextest
    // `ide-editor-e2e` slow-timeout for this suite.
    let status = match tokio::time::timeout(Duration::from_secs(120), child.wait()).await {
        Ok(result) => result.context("waiting for Emacs batch harness")?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            bail!(
                "Emacs batch harness timed out after 120s\nexpression: {}\nstdout log: {}\nstderr log: {}\nstdout:\n{}\nstderr:\n{}",
                expression_path.display(),
                stdout_path.display(),
                stderr_path.display(),
                stdout,
                stderr
            );
        }
    };

    let stdout = std::fs::read_to_string(&stdout_path)
        .with_context(|| format!("reading {}", stdout_path.display()))?;
    let stderr = std::fs::read_to_string(&stderr_path)
        .with_context(|| format!("reading {}", stderr_path.display()))?;
    if !status.success() {
        bail!(
            "Emacs exited with status {}\nexpression: {}\nstdout log: {}\nstderr log: {}\nstdout:\n{}\nstderr:\n{}",
            status,
            expression_path.display(),
            stdout_path.display(),
            stderr_path.display(),
            stdout,
            stderr
        );
    }
    extract_marked_json(&stdout).with_context(|| {
        format!(
            "extracting marked JSON from Emacs stdout\nexpression: {}\nstdout log: {}\nstderr log: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            expression_path.display(),
            stdout_path.display(),
            stderr_path.display()
        )
    })
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let start = stdout.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = stdout[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&stdout[start..end]).context("parsing Emacs JSON payload")
}

fn prepare_workspace(name: &str) -> Result<String> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(3).collect::<String>(),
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
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(suffix);
    // The workspace path is derived from a per-process counter, so it collides
    // with the path used by the same test ordinal in previous runs. The
    // AgentHarbor loop driver synthesizes a single-milestone `.status.org` only
    // when the workspace does not already have one; a stale `.status.org` left
    // behind by an earlier run flips its default supervisor decision from
    // DEVELOPMENT_COMPLETE to CONTINUE_DEVELOPMENT, so the loop never terminates
    // and the task never reaches a terminal status. Start every run from a
    // pristine directory so the pipeline is reproducible.
    let _ = std::fs::remove_dir_all(&workspace);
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
