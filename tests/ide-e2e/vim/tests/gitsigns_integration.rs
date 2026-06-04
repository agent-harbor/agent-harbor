// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use anyhow::{Context, Result};
use ide_e2e_harness::ScenarioHarness;

mod m20_support;

use m20_support::{
    HEAD_A_CONTENT, HEAD_B_CONTENT, SHARED_PATH, assert_daemon_files_include,
    configure_short_socket_dir, nix_vim_plugin_paths, run_neovim_json, scenario_path,
    setup_git_bridge_fixture, sha256_hex,
};

#[tokio::test]
async fn scenario_neovim_gitsigns_refresh_on_reroot() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let plugins = nix_vim_plugin_paths(&["gitsigns-nvim"])?;
    let setup = setup_git_bridge_fixture(&harness, "gitsigns").await?;
    assert_daemon_files_include(&setup.branch_a.daemon_files, SHARED_PATH)?;
    assert_daemon_files_include(&setup.branch_b.daemon_files, SHARED_PATH)?;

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
}})
local daemon = require("agent-harbor.daemon")
daemon.stop_monitor()

local gitsigns = require("gitsigns")
gitsigns.setup({{ watch_gitdir = {{ enable = false }}, auto_attach = false }})

local workspace = require("agent-harbor.workspace")
vim.cmd("edit " .. vim.fn.fnameescape({file_a_json}))
workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
local bufnr = vim.api.nvim_get_current_buf()
local function buffer_text()
  return table.concat(vim.api.nvim_buf_get_lines(bufnr, 0, -1, true), "\n") .. "\n"
end
local function hunk_lines()
  local hunks = gitsigns.get_hunks(bufnr) or {{}}
  local lines = {{}}
  for _, hunk in ipairs(hunks) do
    for _, line in ipairs(hunk.lines or {{}}) do
      table.insert(lines, line)
    end
  end
  return hunks, table.concat(lines, "\n")
end
local function wait_until(timeout_ms, predicate)
  local deadline = (vim.uv or vim.loop).hrtime() + (timeout_ms * 1000000)
  while (vim.uv or vim.loop).hrtime() < deadline do
    if predicate() then
      return true
    end
    vim.cmd("sleep 50m")
  end
  return predicate()
end
wait_until(3000, function()
  local hunks = gitsigns.get_hunks(bufnr)
  return hunks and #hunks > 0
end)
local hunks_a, lines_a = hunk_lines()
local before = buffer_text()

workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})
local reached = wait_until(5000, function()
  local hunks, lines = hunk_lines()
  return vim.api.nvim_buf_get_name(bufnr) == {file_b_json}
    and buffer_text() == {head_b_json}
    and #hunks > 0
    and lines:find("branch%-b") ~= nil
    and lines:find("branch_hash") ~= nil
end)
local hunks_b, lines_b = hunk_lines()
local payload = {{
  reached = reached,
  before = before,
  after = buffer_text(),
  bufferName = vim.api.nvim_buf_get_name(bufnr),
  hunksA = hunks_a,
  hunkLinesA = lines_a,
  hunksB = hunks_b,
  hunkLinesB = lines_b,
  scm = require("agent-harbor.test").scm_state({root_b_json}),
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
daemon.stop_monitor()
os.exit(0)
"#,
            task_a_json = serde_json::to_string(&setup.branch_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.branch_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.branch_id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.branch_id)?,
            file_a_json = serde_json::to_string(&setup.branch_a.root.join(SHARED_PATH))?,
            file_b_json = serde_json::to_string(&setup.branch_b.root.join(SHARED_PATH))?,
            root_b_json = serde_json::to_string(&setup.branch_b.root)?,
            head_b_json = serde_json::to_string(HEAD_B_CONTENT)?,
        ),
        "neovim-m20-gitsigns.lua",
        &plugins,
    )
    .await?;

    assert_eq!(
        state["reached"], true,
        "gitsigns should converge after reroot: {state}"
    );
    assert_eq!(
        state["before"], HEAD_A_CONTENT,
        "branch A precondition: {state}"
    );
    assert_eq!(
        state["after"], HEAD_B_CONTENT,
        "buffer should reload from branch B: {state}"
    );
    assert_eq!(
        state["bufferName"].as_str(),
        Some(setup.branch_b.root.join(SHARED_PATH).to_string_lossy().as_ref()),
        "buffer should be retargeted to branch B path: {state}"
    );
    assert!(
        state["hunkLinesA"].as_str().unwrap_or_default().contains("branch-a"),
        "gitsigns should see branch A hunk before reroot: {state}"
    );
    assert!(
        state["hunkLinesB"].as_str().unwrap_or_default().contains("branch-b")
            && state["hunkLinesB"].as_str().unwrap_or_default().contains("branch_hash"),
        "gitsigns hunks should match branch B diff after reroot: {state}"
    );
    assert!(
        state["scm"]["bridge"]["gitsigns"]["refreshed"].as_u64().unwrap_or_default() >= 2,
        "Agent Harbor reroot hook should refresh gitsigns on initial focus and switch: {state}"
    );
    assert_eq!(
        state["scm"]["state"]["branchId"].as_str(),
        Some(setup.branch_b.branch_id.as_str()),
        "SCM state should carry branch B id: {state}"
    );
    assert_eq!(
        state["scm"]["state"]["sessionId"].as_str(),
        Some(setup.branch_b.session_id.as_str()),
        "SCM state should carry branch B session id: {state}"
    );
    assert_ne!(
        state["scm"]["state"]["baseSnapshot"]["contentId"],
        state["scm"]["state"]["snapshot"]["contentId"],
        "daemon base/head content hashes should differ for branch B: {state}"
    );
    assert_eq!(
        sha256_hex(state["after"].as_str().context("after should be a string")?.as_bytes()),
        setup.branch_b.shared_sha256,
        "branch B buffer hash should match fixture content hash: {state}"
    );

    harness.shutdown().await?;
    Ok(())
}
