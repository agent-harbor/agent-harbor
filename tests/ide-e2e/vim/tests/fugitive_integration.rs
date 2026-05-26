// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use anyhow::Result;
use ide_e2e_harness::ScenarioHarness;

mod m20_support;

use m20_support::{
    BRANCH_A_ONLY, BRANCH_B_ONLY, assert_daemon_files_include, configure_short_socket_dir,
    nix_vim_plugin_paths, run_neovim_json, scenario_path, setup_git_bridge_fixture,
};

#[tokio::test]
async fn scenario_neovim_fugitive_refresh() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let plugins = nix_vim_plugin_paths(&["vim-fugitive"])?;
    let setup = setup_git_bridge_fixture(&harness, "fugitive").await?;
    assert_daemon_files_include(&setup.branch_a.daemon_files, BRANCH_A_ONLY)?;
    assert_daemon_files_include(&setup.branch_b.daemon_files, BRANCH_B_ONLY)?;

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
vim.cmd("runtime plugin/fugitive.vim")

local workspace = require("agent-harbor.workspace")
workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
vim.cmd("lcd " .. vim.fn.fnameescape({root_a_json}))
vim.cmd("silent Git")

local function fugitive_text()
  local fallback_text = ""
  local fallback_name = ""
  for _, bufnr in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(bufnr) then
      local name = vim.api.nvim_buf_get_name(bufnr)
      local ft = vim.bo[bufnr].filetype
      if ft == "fugitive" or ft == "git" or name:find("fugitive://", 1, true) then
        local text = table.concat(vim.api.nvim_buf_get_lines(bufnr, 0, -1, false), "\n")
        if text ~= "" then
          return text, name
        end
        fallback_text = text
        fallback_name = name
      end
    end
  end
  return fallback_text, fallback_name
end

vim.wait(3000, function()
  local text = fugitive_text()
  return text:find({a_only_lua}, 1, true) ~= nil
end, 50)
local text_a, name_a = fugitive_text()

local rest = require("agent-harbor.rest")
local original_task_sessions = rest.task_sessions
local lagged_task_sessions = 0
rest.task_sessions = function(base_url, task_id, opts)
  if task_id == {task_b_json} then
    lagged_task_sessions = lagged_task_sessions + 1
    return {{}}
  end
  return original_task_sessions(base_url, task_id, opts)
end
workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})
rest.task_sessions = original_task_sessions
local reached = vim.wait(5000, function()
  local text = fugitive_text()
  return text:find({b_only_lua}, 1, true) ~= nil
    and text:find({a_only_lua}, 1, true) == nil
end, 50)
local text_b, name_b = fugitive_text()
local payload = {{
  reached = reached,
  textA = text_a,
  textB = text_b,
  nameA = name_a,
  nameB = name_b,
  laggedTaskSessions = lagged_task_sessions,
  cwd = vim.fn.getcwd(0, 0),
  scm = require("agent-harbor.test").scm_state({root_b_json}),
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            task_a_json = serde_json::to_string(&setup.branch_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.branch_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.branch_id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.branch_id)?,
            root_a_json = serde_json::to_string(&setup.branch_a.root)?,
            root_b_json = serde_json::to_string(&setup.branch_b.root)?,
            a_only_lua = serde_json::to_string(BRANCH_A_ONLY)?,
            b_only_lua = serde_json::to_string(BRANCH_B_ONLY)?,
        ),
        "neovim-m20-fugitive.lua",
        &plugins,
    )
    .await?;

    assert_eq!(
        state["reached"], true,
        "fugitive status should converge after reroot: {state}"
    );
    assert!(
        state["laggedTaskSessions"].as_u64().unwrap_or_default() >= 1,
        "test precondition should simulate lagged task-session metadata: {state}"
    );
    assert!(
        state["textA"].as_str().unwrap_or_default().contains(BRANCH_A_ONLY),
        "fugitive precondition should show branch A file: {state}"
    );
    assert!(
        state["textB"].as_str().unwrap_or_default().contains(BRANCH_B_ONLY),
        "fugitive status should show branch B file after reroot: {state}"
    );
    assert!(
        !state["textB"].as_str().unwrap_or_default().contains(BRANCH_A_ONLY),
        "fugitive status after reroot must not show previous branch file: {state}"
    );
    assert!(
        state["scm"]["bridge"]["fugitive"]["refreshed"].as_u64().unwrap_or_default() >= 2,
        "Agent Harbor reroot hook should refresh fugitive state: {state}"
    );
    assert_eq!(
        state["scm"]["state"]["branchId"].as_str(),
        Some(setup.branch_b.branch_id.as_str()),
        "SCM state should carry branch B id: {state}"
    );
    assert_ne!(
        state["scm"]["state"]["baseSnapshot"]["contentId"],
        state["scm"]["state"]["snapshot"]["contentId"],
        "daemon base/head hashes should prove branch B diff state: {state}"
    );

    harness.shutdown().await?;
    Ok(())
}
