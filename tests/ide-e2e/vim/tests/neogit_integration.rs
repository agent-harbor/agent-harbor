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
async fn scenario_neovim_neogit_refresh() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let plugins = nix_vim_plugin_paths(&["plenary-nvim", "neogit"])?;
    let setup = setup_git_bridge_fixture(&harness, "neogit").await?;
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
    probe_timeout_ms = 5000,
    auto_start = false,
  }},
}})
local daemon = require("agent-harbor.daemon")
daemon.stop_monitor()

local neogit = require("neogit")
neogit.setup({{
  disable_builtin_notifications = true,
  integrations = {{
    diffview = false,
    telescope = false,
  }},
}})

local workspace = require("agent-harbor.workspace")
workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
neogit.open({{ cwd = {root_a_json}, kind = "replace" }})

local function neogit_text()
  for _, bufnr in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(bufnr) and vim.bo[bufnr].filetype == "NeogitStatus" then
      return table.concat(vim.api.nvim_buf_get_lines(bufnr, 0, -1, false), "\n"), vim.api.nvim_buf_get_name(bufnr)
    end
  end
  return "", ""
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

wait_until(5000, function()
  local text = neogit_text()
  return text:find({a_only_lua}, 1, true) ~= nil
end)
local text_a, name_a = neogit_text()

workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})
local reached = wait_until(7000, function()
  local text = neogit_text()
  return text:find({b_only_lua}, 1, true) ~= nil
    and text:find({a_only_lua}, 1, true) == nil
end)
local text_b, name_b = neogit_text()
local payload = {{
  reached = reached,
  textA = text_a,
  textB = text_b,
  nameA = name_a,
  nameB = name_b,
  cwd = vim.fn.getcwd(0, 0),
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
            root_a_json = serde_json::to_string(&setup.branch_a.root)?,
            root_b_json = serde_json::to_string(&setup.branch_b.root)?,
            a_only_lua = serde_json::to_string(BRANCH_A_ONLY)?,
            b_only_lua = serde_json::to_string(BRANCH_B_ONLY)?,
        ),
        "neovim-m20-neogit.lua",
        &plugins,
    )
    .await?;

    assert_eq!(
        state["reached"], true,
        "neogit status should converge after reroot: {state}"
    );
    assert!(
        state["textA"].as_str().unwrap_or_default().contains(BRANCH_A_ONLY),
        "neogit precondition should show branch A file: {state}"
    );
    assert!(
        state["textB"].as_str().unwrap_or_default().contains(BRANCH_B_ONLY),
        "neogit status should show branch B file after reroot: {state}"
    );
    assert!(
        !state["textB"].as_str().unwrap_or_default().contains(BRANCH_A_ONLY),
        "neogit status after reroot must not show previous branch file: {state}"
    );
    assert!(
        state["scm"]["bridge"]["neogit"]["refreshed"].as_u64().unwrap_or_default() >= 2,
        "Agent Harbor reroot hook should refresh neogit state: {state}"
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
