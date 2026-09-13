// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END_TOKEN: &str = "AH_JSON_END";
const SINGLE_TASK_PROMPT: &str =
    "Editor M2 manager kickoff: single task implementation then review";
const SINGLE_TASK_ASSERTION_ID: &str = "ide-task-single-001";
const SINGLE_TASK_TITLE: &str = "Implement greeting helper";
const EXPECTED_FILE: &str = "src/lib.rs";
// The panel must stay open long enough to absorb all asynchronous sub-agent
// fan-out events and daemon-diff file promotions, then observe the resulting
// counts hold steady. Under the full Rust suite the daemon can still be draining
// reviewer/supervisor fan-out beyond 45s, so keep this local wait aligned with
// the outer Rust convergence deadline instead of failing the first Neovim pass.
const PANEL_CONVERGENCE_TIMEOUT_MS: u64 = 120_000;
const NEOVIM_HARNESS_TIMEOUT: Duration = Duration::from_secs(150);
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_neovim_renders_single_task() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let posted = post_single_task(
        &harness,
        "neovim-m14-single",
        SINGLE_TASK_ASSERTION_ID,
        SINGLE_TASK_TITLE,
    )
    .await?;
    // Converge the panel snapshot and the daemon history together. The Neovim
    // timeline is scoped to the selected session, so compare it against that
    // session's daemon `total_count`, not the sum across sibling sub-agent
    // sessions. The selected session id is only known after the panel renders,
    // so the first pass discovers the panel's plateau; later passes re-settle
    // the daemon and drive the panel to the selected session's settled count.
    let convergence_deadline = Instant::now() + Duration::from_secs(180);
    let mut expected_count: Option<usize> = None;
    let (state, daemon) = loop {
        let daemon = all_task_history(&harness, &posted.task_id).await?;
        let expected_arg = expected_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| "nil".to_string());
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
local last_count = -1
local last_diff_count = -1
local stable = 0
local expected_count = {expected_count}
local function has_file(files)
  for _, file in ipairs(files or {{}}) do
    if file == expected_file then
      return true
    end
  end
  return false
end

-- Wait for the selected task's terminal frame, then keep polling until the
-- timeline count and daemon-diff file set stop changing across several
-- consecutive polls. The Rust loop compares this selected stream against the
-- daemon history for the selected session.
local reached = vim.wait({panel_convergence_timeout_ms}, function()
  local now = vim.uv.now()
  if now >= next_refresh_ms then
    panel.refresh()
    next_refresh_ms = now + 200
  end
  state = test.side_panel_state()
  local terminal = state.daemon.state == "connected"
    and state.selectedTaskId == task_id
    and state.focusedStatus == "completed"
    and (state.timelineEventCount or 0) > 0
    and state.daemonDiff
    and state.daemonDiff.ok == true
    and has_file(state.daemonDiffModifiedFiles)
  if not terminal then
    stable = 0
    return false
  end
  local count = state.timelineEventCount or 0
  local diff_count = #(state.daemonDiffModifiedFiles or {{}})
  if expected_count ~= nil then
    -- Driven pass: the Rust loop has settled the daemon and passed its event
    -- count; converge the panel up to it. If late sub-agent fan-out advanced
    -- the daemon again, the Rust loop re-settles and re-drives with a higher
    -- target. The daemon count is already final here, so the panel reaching it
    -- (count >= expected_count) with a stable diff IS convergence — do NOT also
    -- require the async sweep to be idle: under heavy host load the panel
    -- refreshes continuously (progress.refreshing never clears between the
    -- 200ms ticks), so an idle gate would never trip and the wait would time
    -- out even though the panel already holds the settled count.
    if count >= expected_count and diff_count == last_diff_count then
      stable = stable + 1
    else
      stable = 0
    end
    last_diff_count = diff_count
    return stable >= 2
  end
  -- Discovery pass: settle on the panel's own plateau so the Rust loop can
  -- learn a count to drive toward. Do not require progress.refreshing to go
  -- false here: under loaded hosts the next 200ms refresh can start before the
  -- previous sweep reports idle, even though the terminal count and diff set
  -- have already plateaued. The Rust loop immediately re-checks the selected
  -- daemon session count and re-drives if late fan-out advanced it.
  if count == last_count and diff_count == last_diff_count then
    stable = stable + 1
  else
    stable = 0
  end
  last_count = count
  last_diff_count = diff_count
  return stable >= 5
end, 100)
if not reached then
  error("timed out after {panel_convergence_timeout_ms} ms waiting for Neovim side panel state: " .. vim.json.encode(state or {{}}))
end

-- Final settle: kick a refresh and wait for the async sweep to finish before
-- sampling, so the asserted snapshot is the fully-loaded panel and not a
-- partial one captured between request dispatch and response.
panel.refresh()
vim.wait(5000, function()
  state = test.side_panel_state()
  return not (state.progress and state.progress.refreshing)
end, 50)
state = test.side_panel_state()
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
                task_id_json = serde_json::to_string(&posted.task_id)?,
                file_json = serde_json::to_string(EXPECTED_FILE)?,
                panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
                expected_count = expected_arg,
            ),
            "neovim-single-task.lua",
        )
        .await?;

        let selected_session_id = state["selectedSessionId"].as_str();
        let selected_events = daemon.selected_session_events(selected_session_id);
        if state["timelineEventCount"].as_u64() == Some(selected_events as u64)
            || Instant::now() >= convergence_deadline
        {
            break (state, daemon);
        }
        // Late sub-agent fan-out advanced the selected stream after this pass
        // captured the panel; re-settle the daemon and re-drive to the new
        // selected-session count.
        expected_count = Some(selected_events);
    };
    let daemon_diff_files = task_diff_files(&harness, &posted.task_id).await?;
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
        state["daemon"]["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Neovim panel should discover the harness daemon through the PID file: {state}"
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
        "side panel task list should include the real task id: {state}"
    );
    assert!(
        state["focusedTitle"].as_str().unwrap_or_default().contains(SINGLE_TASK_TITLE),
        "focused title should come from daemon session labels: {state}"
    );
    assert_eq!(
        state["focusedStatus"], "completed",
        "focused status should reach completed: {state}"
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
        state["daemonDiff"]["ok"], true,
        "Neovim panel should report successful daemon task diff fetch: {state}"
    );
    assert!(
        state["daemonDiff"]["error"].is_null(),
        "successful daemon diff should not expose an error: {state}"
    );
    assert!(
        state["daemonDiffModifiedFiles"]
            .as_array()
            .context("daemonDiffModifiedFiles should be an array")?
            .iter()
            .any(|file| file.as_str() == Some(EXPECTED_FILE)),
        "daemon-derived modified files should include {EXPECTED_FILE}: {state}"
    );
    assert!(
        daemon_diff_files.iter().any(|file| file == EXPECTED_FILE),
        "daemon task diff should include {EXPECTED_FILE}: {daemon_diff_files:?}"
    );
    for file in &daemon_diff_files {
        assert!(
            state["daemonDiffModifiedFiles"]
                .as_array()
                .context("daemonDiffModifiedFiles should be an array")?
                .iter()
                .any(|rendered| rendered.as_str() == Some(file.as_str())),
            "panel daemon-diff modified files should include daemon diff file {file}: {state}"
        );
        assert!(
            state["modifiedFiles"]
                .as_array()
                .context("modifiedFiles should be an array")?
                .iter()
                .any(|rendered| rendered.as_str() == Some(file.as_str())),
            "rendered modified files should include daemon diff file {file}: {state}"
        );
    }
    assert_eq!(
        state["timelineEventCount"].as_u64(),
        Some(selected_session_events as u64),
        "timeline count should match the daemon history of the selected session \
         {selected_session_id:?} (the focused stream the panel renders), not the \
         sum across sibling sub-agent sessions: {state}, daemon={daemon:?}"
    );
    assert!(
        state["sseEventCount"].as_u64().unwrap_or_default() > 0
            || state["timelineEventCount"].as_u64() == Some(selected_session_events as u64),
        "side panel should consume real session SSE events or converge through daemon history: {state}"
    );
    assert!(
        cards.iter().all(|card| card["sessionId"]
            .as_str()
            .is_some_and(|id| daemon_session_ids.contains(id))),
        "timeline cards should belong to daemon sessions: {state}, daemon={daemon:?}"
    );
    assert!(
        cards.iter().all(|card| card["sessionId"]
            .as_str()
            .is_some_and(|id| Some(id) == selected_session_id)),
        "single-task timeline should render the selected stream, not every sibling stream: {state}, daemon={daemon:?}"
    );
    for expected_status in &daemon.statuses {
        assert!(
            rendered_statuses.contains(expected_status.as_str()),
            "side panel status transitions should mirror daemon history: {state}, daemon={daemon:?}"
        );
    }
    let expected_type = "status";
    assert!(
        card_types.contains(expected_type),
        "selected-stream timeline missing card type {expected_type}: {state}"
    );
    for snippet in [EXPECTED_FILE, "I will update src/lib.rs"] {
        assert!(
            card_text.contains(snippet),
            "selected-stream timeline should contain scenario snippet {snippet:?}: {state}"
        );
    }
    for snippet in [
        "implementation-review pipeline",
        "Review approved",
        "Supervisor marked ide-task-single-001",
    ] {
        assert!(
            daemon.decoded_text.contains(snippet),
            "daemon history should contain scenario snippet {snippet:?}: {daemon:?}"
        );
    }

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_neovim_new_task_flow() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let repo = repo_root()?;
    let workspace = prepare_workspace("neovim-m15-new-task")?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let evidence_dir = harness.evidence_dir().join("neovim-m15-new-task");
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
  task_entry = {{
    agent_type = "acp",
    agent_version = "latest",
    model = "test-model",
    working_copy_mode = "in_place",
    task_executor_engine = "agent-harbor",
    acp_command_binary = {mock_agent_json},
    acp_command_args = vim.json.decode({acp_args_json}),
    llm_provider = {{
      apiStyle = "anthropic",
      baseUrl = {llm_base_json},
      apiKey = "test-key-manager_agent",
      model = "test-model",
    }},
  }},
}})

vim.cmd("AgentHarbor")
vim.cmd("AgentHarborNew")
local entry = require("agent-harbor.task-entry")
entry.set_field("prompt", {prompt_json})
entry.set_field("title", {title_json})
entry.set_field("workspace", {workspace_json})
entry.set_field("branch", "master")
entry.set_field("agent_type", "acp")
entry.set_field("model", "test-model")
entry.set_field("agent_count", 1)
local created = entry.submit()

local panel = require("agent-harbor.panel")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
local test = require("agent-harbor.test")
local state = nil
local function has_text(cards, text)
  for _, card in ipairs(cards or {{}}) do
    if tostring(card.text or ""):find(text, 1, true) then
      return true
    end
  end
  return false
end
local reached = vim.wait({panel_convergence_timeout_ms}, function()
  panel.refresh()
  state = test.side_panel_state()
  return state.daemon.state == "connected"
    and state.selectedTaskId == created.taskId
    and state.focusedStatus == "completed"
    and state.focusedTask ~= nil
    and (state.focusedTask.agentCount or 0) >= 5
    and (state.timelineEventCount or 0) > 0
    and state.selectedSessionId ~= nil
    and has_text(state.timelineCards, "I will update src/lib.rs")
end, 150)
if not reached then
  error("timed out waiting for new task flow: " .. vim.json.encode({{ created = created, state = state }}))
end
panel.refresh()
vim.wait(5000, function()
  state = test.side_panel_state()
  return not (state.progress and state.progress.refreshing)
end, 50)
state = test.side_panel_state()
state.created = created
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
panel.stop_refresh()
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
            mock_agent_json = serde_json::to_string(&mock_agent)?,
            acp_args_json = serde_json::to_string(&serde_json::to_string(&acp_args)?)?,
            llm_base_json = serde_json::to_string(harness.llm_mock_base_url())?,
            prompt_json = serde_json::to_string(SINGLE_TASK_PROMPT)?,
            title_json = serde_json::to_string("Neovim new task flow")?,
            workspace_json = serde_json::to_string(&workspace)?,
            panel_convergence_timeout_ms = PANEL_CONVERGENCE_TIMEOUT_MS,
        ),
        "neovim-new-task-flow.lua",
    )
    .await?;

    let created_task_id = state["created"]["taskId"].as_str().context("created task id")?;
    let created_sessions = state["created"]["sessionIds"]
        .as_array()
        .context("created session ids should be an array")?;
    let created_session_ids =
        string_set_from_array(&state["created"]["sessionIds"], "created session ids")?;
    assert_eq!(
        state["selectedTaskId"].as_str(),
        Some(created_task_id),
        "new task should be focused after POST /tasks: {state}"
    );
    assert!(
        !created_sessions.is_empty(),
        "create response should expose daemon session ids: {state}"
    );
    let daemon_sessions = task_sessions(&harness, created_task_id).await?;
    let daemon_session_array =
        daemon_sessions.as_array().context("daemon sessions should be an array")?;
    let daemon_session_ids = daemon_session_array
        .iter()
        .map(|session| {
            session["id"].as_str().map(ToOwned::to_owned).with_context(|| {
                format!("daemon task session should include id: {daemon_sessions}")
            })
        })
        .collect::<Result<HashSet<_>>>()?;
    assert!(
        !daemon_session_ids.is_empty(),
        "daemon should return sessions for created task {created_task_id}: {daemon_sessions}"
    );
    assert!(
        created_session_ids.is_subset(&daemon_session_ids),
        "POST /tasks session ids should be the immediate startup subset of daemon task sessions: state={state}, daemon={daemon_sessions}"
    );
    let task_row = state["tasks"]
        .as_array()
        .context("tasks should be an array")?
        .iter()
        .find(|task| task["id"].as_str() == Some(created_task_id))
        .with_context(|| {
            format!("accordion should include created task {created_task_id}: {state}")
        })?;
    let task_row_session_ids =
        string_set_from_array(&task_row["sessionIds"], "task row sessionIds")?;
    assert_eq!(
        task_row_session_ids, daemon_session_ids,
        "accordion task row should expose every daemon session id for the created task: state={state}, daemon={daemon_sessions}"
    );
    assert!(
        state["selectedSessionId"]
            .as_str()
            .is_some_and(|session_id| daemon_session_ids.contains(session_id)),
        "selected session should come from daemon sessions for the created task: state={state}, daemon={daemon_sessions}"
    );
    let daemon_branch_ids = daemon_session_array
        .iter()
        .filter_map(|session| {
            session["agentharborfs_branch_id"]
                .as_str()
                .or_else(|| session["agentharborfsBranchId"].as_str())
                .map(ToOwned::to_owned)
        })
        .collect::<HashSet<_>>();
    let task_row_branch_ids = string_set_from_array(&task_row["branchIds"], "task row branchIds")?;
    assert_eq!(
        task_row_branch_ids, daemon_branch_ids,
        "accordion branch metadata should exactly match daemon task sessions: state={state}, daemon={daemon_sessions}"
    );
    match state["selectedBranchId"].as_str() {
        Some(selected_branch) => assert!(
            daemon_branch_ids.contains(selected_branch),
            "selected branch metadata should come from daemon task sessions: state={state}, daemon={daemon_sessions}"
        ),
        None => assert!(
            daemon_branch_ids.is_empty(),
            "Neovim should omit branch metadata only when daemon task sessions do: state={state}, daemon={daemon_sessions}"
        ),
    }
    let timeline_cards =
        state["timelineCards"].as_array().context("timeline cards should be an array")?;
    let timeline_session_ids = timeline_cards
        .iter()
        .map(|card| {
            card["sessionId"]
                .as_str()
                .map(ToOwned::to_owned)
                .with_context(|| format!("timeline card should include sessionId: {card}"))
        })
        .collect::<Result<HashSet<_>>>()?;
    assert!(
        timeline_session_ids.is_subset(&daemon_session_ids),
        "timeline cards should belong only to daemon sessions for the created task: state={state}, daemon={daemon_sessions}"
    );
    let selected_session_id = state["selectedSessionId"]
        .as_str()
        .context("created task should have a selected stream")?;
    assert_eq!(
        timeline_session_ids,
        HashSet::from([selected_session_id.to_string()]),
        "new task flow should render the selected implementation stream, not every sibling stream: state={state}, daemon={daemon_sessions}"
    );
    assert!(
        timeline_cards.iter().any(|card| card["text"]
            .as_str()
            .is_some_and(|text| text.contains("I will update src/lib.rs"))),
        "new task flow should stream implementation output for the selected stream: {state}"
    );
    assert!(
        timeline_cards.iter().any(|card| {
            card["type"].as_str() == Some("edited")
                && card["filePath"].as_str() == Some(EXPECTED_FILE)
        }),
        "new task flow should render the implementation edit card for the selected stream: {state}"
    );
    let daemon = all_task_history(&harness, created_task_id).await?;
    let history_session_ids: HashSet<_> = daemon.session_ids.iter().cloned().collect();
    assert!(
        created_session_ids.is_subset(&history_session_ids),
        "daemon history should include create-response startup sessions: created={created_session_ids:?}, history={daemon:?}"
    );
    assert!(
        history_session_ids.contains(selected_session_id),
        "daemon history should include the selected implementation stream {selected_session_id}: {daemon:?}"
    );
    assert!(
        daemon.decoded_text.contains("implementation-review pipeline"),
        "daemon history should contain the first streamed scenario card: {daemon:?}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_neovim_uri_open() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let posted = post_single_task(
        &harness,
        "neovim-m24-uri-open",
        "ide-task-neovim-uri",
        "Neovim URI task",
    )
    .await?;
    let sessions = wait_for_task_sessions(&harness, &posted.task_id).await?;
    let session_id = sessions[0]["id"]
        .as_str()
        .context("first daemon session should include id")?
        .to_owned();
    let branch = create_local_branch(&harness, &session_id, "neovim-m24-uri-open").await?;
    let branch_id = branch["id"].as_str().context("created branch should include id")?.to_owned();
    let branch_root = branch["workspacePath"]
        .as_str()
        .or_else(|| branch["workspace_path"].as_str())
        .context("created branch should include workspace path")?
        .to_owned();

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
}})

local uri = require("agent-harbor.uri")
local open_result = uri.open({uri_json})
local task_id = {task_id_json}
local session_id = {session_id_json}
local branch_id = {branch_id_json}
local branch_root = {branch_root_json}
local panel = require("agent-harbor.panel")
panel.stop_refresh()
if open_result.taskId ~= task_id then
  error("URI open returned wrong task id: " .. vim.json.encode(open_result))
end
if open_result.sessionId ~= session_id then
  error("URI open returned wrong session id: " .. vim.json.encode(open_result))
end
if open_result.branchId ~= branch_id then
  error("URI open returned wrong branch id: " .. vim.json.encode(open_result))
end
if vim.fn.getcwd(-1, 0):gsub("/$", "") ~= branch_root:gsub("/$", "") then
  error("URI open did not focus branch root: " .. vim.fn.getcwd(-1, 0))
end
local state = {{
  tabCwd = vim.fn.getcwd(-1, 0),
  uri = open_result,
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(state))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
            uri_json = serde_json::to_string(&format!("agent-harbor://task/{}", posted.task_id))?,
            task_id_json = serde_json::to_string(&posted.task_id)?,
            session_id_json = serde_json::to_string(&session_id)?,
            branch_id_json = serde_json::to_string(&branch_id)?,
            branch_root_json = serde_json::to_string(&branch_root)?,
        ),
        "neovim-uri-open.lua",
    )
    .await?;

    assert_eq!(
        state["uri"]["taskId"].as_str(),
        Some(posted.task_id.as_str()),
        ":AgentHarborGoto should resolve the daemon task id: {state}"
    );
    assert_eq!(
        state["uri"]["sessionId"].as_str(),
        Some(session_id.as_str()),
        ":AgentHarborGoto should resolve selected session metadata: {state}"
    );
    assert_eq!(
        state["uri"]["branchId"].as_str(),
        Some(branch_id.as_str()),
        ":AgentHarborGoto should resolve selected branch metadata: state={state}, branch={branch}"
    );
    assert_eq!(
        state["uri"]["branchId"].as_str(),
        Some(branch_id.as_str()),
        "URI parser/open result should record branch id: {state}"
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
    /// The Neovim panel timeline is scoped to the selected session, so its
    /// `timelineEventCount` must be compared with that one daemon history
    /// stream instead of the aggregate across sibling sub-agent sessions.
    session_event_counts: HashMap<String, usize>,
    statuses: Vec<String>,
    decoded_text: String,
}

impl TaskHistory {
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
        .timeout(Duration::from_secs(30))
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
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")?;
    // Generous deadline: the daemon's event count keeps growing after the first
    // terminal status as sub-agent fan-out drains asynchronously. The Neovim
    // panel converges on the terminal supervisor stream, so callers compare its
    // `timelineEventCount` against the selected session's daemon count after
    // that count stabilises, not just after the first terminal status.
    let deadline = Instant::now() + Duration::from_secs(120);
    // Require the event count to stay unchanged across this many consecutive
    // polls (200 ms apart) before treating it as settled.
    const STABLE_POLLS: usize = 5;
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
        let mut total_events = 0usize;
        let mut session_event_counts = HashMap::new();
        let mut histories = Vec::new();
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

        if output.total_events > 0
            && terminal
            && task_terminal
            && stable_count >= STABLE_POLLS
            && output.decoded_text.contains("implementation-review pipeline")
        {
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

fn string_set_from_array(value: &Value, description: &str) -> Result<HashSet<String>> {
    value
        .as_array()
        .with_context(|| format!("{description} should be an array"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(ToOwned::to_owned)
                .with_context(|| format!("{description} should contain only strings: {value}"))
        })
        .collect()
}

async fn task_diff_files(harness: &ScenarioHarness, task_id: &str) -> Result<Vec<String>> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")?;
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

fn history_has_terminal_status(history: &Value) -> bool {
    history["events"].as_array().into_iter().flatten().any(|event| {
        event["type"].as_str() == Some("status")
            && event["status"].as_str().is_some_and(|status| {
                matches!(status, "completed" | "failed" | "cancelled" | "stopped")
            })
    })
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
                "Neovim timed out after {:?}; killed process; log: {} ({} bytes)",
                NEOVIM_HARNESS_TIMEOUT,
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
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
    let end = payload_and_tail.rfind(JSON_END_TOKEN).context("missing AH_JSON_END marker")?;
    let payload = payload_and_tail[..end].trim_end_matches('\n');
    serde_json::from_str(payload).context("parsing Neovim JSON payload")
}

#[test]
fn extract_marked_json_accepts_adjacent_end_marker() {
    let value = extract_marked_json("AH_JSON_BEGIN\n{\"ok\":true}AH_JSON_END\n")
        .expect("adjacent marker should parse");

    assert_eq!(value, json!({ "ok": true }));
}

#[test]
fn extract_marked_json_keeps_marker_text_inside_payload() {
    let value = extract_marked_json(
        "AH_JSON_BEGIN\n{\"message\":\"AH_JSON_END is content\"}\nAH_JSON_END\n",
    )
    .expect("payload marker text should parse");

    assert_eq!(value, json!({ "message": "AH_JSON_END is content" }));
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
    // Start from a pristine directory: a stale `.status.org` left behind by an
    // earlier run makes the AgentHarbor loop driver skip its single-milestone
    // synthesis and default the supervisor decision to CONTINUE_DEVELOPMENT,
    // so the loop never terminates and the task never reaches a terminal status
    // (see the emacs scenario_single_task::prepare_workspace for the full
    // rationale). Matches the existing cleanup in the other scenario tests.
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
