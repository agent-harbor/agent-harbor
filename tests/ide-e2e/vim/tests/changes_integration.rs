// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use anyhow::Result;
use ide_e2e_harness::ScenarioHarness;
use serde_json::Value;

mod m20_support;

use m20_support::{
    HEAD_B_CONTENT, SHARED_PATH, assert_daemon_files_include, configure_short_socket_dir, get_json,
    run_neovim_json, scenario_path, setup_git_bridge_fixture,
};

#[tokio::test]
async fn scenario_neovim_agent_harbor_changes_buffer_flow() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_git_bridge_fixture(&harness, "changes").await?;
    assert_daemon_files_include(&setup.branch_b.daemon_files, SHARED_PATH)?;

    let message = "M20 checkpoint from Neovim AgentHarborChanges";
    let state = run_neovim_json(
        &harness,
        &format!(
            r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 100,
    probe_timeout_ms = 1000,
    auto_start = false,
  }},
}})

local rest = require("agent-harbor.rest")
local original_session_file_content = rest.session_file_content
local content_calls = {{}}
rest.session_file_content = function(base_url, session_id, path, snapshot_id, opts)
  table.insert(content_calls, {{
    sessionId = session_id,
    path = path,
    snapshotId = snapshot_id,
  }})
  return original_session_file_content(base_url, session_id, path, snapshot_id, opts)
end

local scm = require("agent-harbor.scm")
local workspace = require("agent-harbor.workspace")
workspace.focus({task_json}, {{ branch_id = {branch_json} }})
vim.cmd("lcd " .. vim.fn.fnameescape({root_json}))

local function feed(keys)
  vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes(keys, true, false, true), "x", false)
end

local function buffer_lines(bufnr)
  if not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return {{}}
  end
  return vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
end

local function buffer_text(bufnr)
  return table.concat(buffer_lines(bufnr), "\n")
end

local function find_line(bufnr, needle)
  for idx, line in ipairs(buffer_lines(bufnr)) do
    if line:find(needle, 1, true) then
      return idx
    end
  end
  return nil
end

local function open_changes()
  vim.cmd("AgentHarborChanges")
  if scm.state.winid and vim.api.nvim_win_is_valid(scm.state.winid) then
    vim.api.nvim_set_current_win(scm.state.winid)
  end
  return scm.state.bufnr
end

local changes_bufnr = open_changes()
local changes_ready = vim.wait(5000, function()
  return find_line(scm.state.bufnr, {shared_path_json}) ~= nil
end, 50)

local row = find_line(changes_bufnr, {shared_path_json})
if row then
  vim.api.nvim_win_set_cursor(0, {{ row, 0 }})
  feed("<CR>")
end
local open_reached = vim.wait(3000, function()
  return vim.api.nvim_buf_get_name(0) == {file_json}
    and buffer_text(0) == {head_json_no_trailing}
end, 50)
local opened_name = vim.api.nvim_buf_get_name(0)
local opened_text = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, true), "\n") .. "\n"

changes_bufnr = open_changes()
local reopened_reached = vim.wait(3000, function()
  return vim.api.nvim_get_current_buf() == scm.state.bufnr
    and find_line(scm.state.bufnr, {shared_path_json}) ~= nil
end, 50)

row = find_line(changes_bufnr, {shared_path_json})
if row then
  vim.api.nvim_win_set_cursor(0, {{ row, 0 }})
  feed("<Tab>")
end
local diff_reached = vim.wait(5000, function()
  local text = buffer_text(scm.state.bufnr)
  return text:find("--- base:", 1, true) ~= nil
    and text:find("+++ head:", 1, true) ~= nil
    and text:find('-    "base"', 1, true) ~= nil
    and text:find('+    "branch%-b"', 1, false) ~= nil
    and text:find("+pub fn branch_hash", 1, true) ~= nil
    and #content_calls >= 2
end, 50)
local diff_text = buffer_text(scm.state.bufnr)
local before_checkpoint = require("agent-harbor.test").scm_state({root_json})

row = find_line(changes_bufnr, {shared_path_json})
if row then
  vim.api.nvim_win_set_cursor(0, {{ row, 0 }})
  feed("<C-c>")
end
local checkpoint_opened = vim.wait(3000, function()
  return vim.api.nvim_buf_get_name(0):find("Agent Harbor Checkpoint", 1, true) ~= nil
    and vim.bo.filetype == "gitcommit"
end, 50)
local checkpoint_bufnr = vim.api.nvim_get_current_buf()
if checkpoint_opened then
  vim.cmd("stopinsert")
  vim.api.nvim_buf_set_lines(checkpoint_bufnr, 0, 1, false, {{ {message_json} }})
  feed("<C-c>")
end
local checkpoint_submitted = vim.wait(7000, function()
  local response = scm.state.last_checkpoint_response
  return response ~= nil and response.message == {message_json}
end, 50)
local after_checkpoint = require("agent-harbor.test").scm_state({root_json})
local after_text = buffer_text(scm.state.bufnr)

local payload = {{
  changesReady = changes_ready,
  openReached = open_reached,
  openedName = opened_name,
  openedText = opened_text,
  reopenedReached = reopened_reached,
  diffReached = diff_reached,
  diffText = diff_text,
  contentCalls = content_calls,
  checkpointOpened = checkpoint_opened,
  checkpointSubmitted = checkpoint_submitted,
  response = scm.state.last_checkpoint_response,
  before = before_checkpoint,
  after = after_checkpoint,
  afterText = after_text,
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            task_json = serde_json::to_string(&setup.branch_b.task_id)?,
            branch_json = serde_json::to_string(&setup.branch_b.branch_id)?,
            root_json = serde_json::to_string(&setup.branch_b.root)?,
            file_json = serde_json::to_string(&setup.branch_b.root.join(SHARED_PATH))?,
            shared_path_json = serde_json::to_string(SHARED_PATH)?,
            head_json_no_trailing = serde_json::to_string(HEAD_B_CONTENT.trim_end())?,
            message_json = serde_json::to_string(message)?,
        ),
        "neovim-m20-changes.lua",
        &[],
    )
    .await?;

    assert_eq!(
        state["changesReady"], true,
        ":AgentHarborChanges should render daemon-reported files: {state}"
    );
    assert_eq!(
        state["openReached"], true,
        "<CR> should open the daemon-reported file: {state}"
    );
    assert_eq!(
        state["openedName"].as_str(),
        Some(setup.branch_b.root.join(SHARED_PATH).to_string_lossy().as_ref()),
        "<CR> should open the file from the focused branch workspace: {state}"
    );
    assert_eq!(
        state["openedText"].as_str(),
        Some(HEAD_B_CONTENT),
        "opened file bytes should match branch B workspace content: {state}"
    );
    assert_eq!(
        state["reopenedReached"], true,
        ":AgentHarborChanges should reopen its buffer after <CR> edits the window: {state}"
    );
    assert_eq!(
        state["diffReached"], true,
        "<Tab> should expand a daemon snapshot-content diff: {state}"
    );
    assert!(
        state["diffText"].as_str().unwrap_or_default().contains("\"base\""),
        "expanded diff should include daemon base content: {state}"
    );
    assert!(
        state["diffText"].as_str().unwrap_or_default().contains("branch_hash"),
        "expanded diff should include daemon head content: {state}"
    );
    assert_content_call(
        &state,
        &setup.branch_b.session_id,
        SHARED_PATH,
        setup.branch_b.daemon_files["baseSnapshot"]["id"]
            .as_str()
            .expect("base snapshot id"),
    );
    assert_content_call(
        &state,
        &setup.branch_b.session_id,
        SHARED_PATH,
        setup.branch_b.daemon_files["snapshot"]["id"]
            .as_str()
            .expect("head snapshot id"),
    );
    assert_eq!(
        state["checkpointOpened"], true,
        "<C-c> should open the checkpoint message buffer: {state}"
    );
    assert_eq!(
        state["checkpointSubmitted"], true,
        "<C-c> in checkpoint buffer should submit the message: {state}"
    );
    assert_eq!(
        state["response"]["message"].as_str(),
        Some(message),
        "checkpoint response should echo the submitted message: {state}"
    );
    assert_eq!(
        state["response"]["branchId"].as_str(),
        Some(setup.branch_b.branch_id.as_str()),
        "checkpoint response should record the branch id: {state}"
    );
    assert_eq!(
        state["response"]["sessionId"].as_str(),
        Some(setup.branch_b.session_id.as_str()),
        "checkpoint response should record the session id: {state}"
    );
    assert_ne!(
        state["before"]["state"]["snapshot"]["id"].as_str(),
        state["response"]["snapshot"]["id"].as_str(),
        "checkpoint should create a new head snapshot: {state}"
    );
    assert_eq!(
        state["after"]["state"]["snapshot"]["id"].as_str(),
        state["response"]["snapshot"]["id"].as_str(),
        "post-checkpoint refresh should use the checkpoint snapshot: {state}"
    );
    assert!(
        state["afterText"].as_str().unwrap_or_default().contains(
            state["response"]["snapshot"]["contentId"]
                .as_str()
                .expect("checkpoint content id")
        ),
        "post-checkpoint changes buffer should render refreshed head content id: {state}"
    );

    let session = get_json(
        &harness,
        &format!("/api/v1/sessions/{}", setup.branch_b.session_id),
    )
    .await?;
    assert_eq!(
        session["agentfsBranchId"].as_str(),
        Some(setup.branch_b.branch_id.as_str()),
        "daemon session metadata should record checkpoint branch id: {session}"
    );
    assert_eq!(
        session["headSnapshot"]["id"].as_str(),
        state["response"]["snapshot"]["id"].as_str(),
        "daemon session metadata should record checkpoint head snapshot: session={session}, state={state}"
    );

    let timeline = get_json(
        &harness,
        &format!("/api/v1/sessions/{}/timeline", setup.branch_b.session_id),
    )
    .await?;
    assert!(
        timeline_has_checkpoint(
            &timeline,
            message,
            state["response"]["snapshot"]["id"].as_str().expect("checkpoint snapshot id")
        ),
        "daemon timeline should record checkpoint message and snapshot: {timeline}"
    );

    harness.shutdown().await?;
    Ok(())
}

fn assert_content_call(state: &Value, session_id: &str, path: &str, snapshot_id: &str) {
    assert!(
        state["contentCalls"].as_array().into_iter().flatten().any(|call| {
            call["sessionId"].as_str() == Some(session_id)
                && call["path"].as_str() == Some(path)
                && call["snapshotId"].as_str() == Some(snapshot_id)
        }),
        "expected session_file_content call for session={session_id} path={path} snapshot={snapshot_id}: {state}"
    );
}

fn timeline_has_checkpoint(timeline: &Value, message: &str, snapshot_id: &str) -> bool {
    timeline["moments"].as_array().into_iter().flatten().any(|moment| {
        moment["kind"].as_str() == Some("checkpoint")
            && moment["label"].as_str() == Some(message)
            && moment["fsSnapshotId"].as_str() == Some(snapshot_id)
    })
}
