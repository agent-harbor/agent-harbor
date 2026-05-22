// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const THEME_PATH: &str = "src/theme.ts";
const SHARED_PATH: &str = "src/shared.ts";
const DELETED_PATH: &str = "src/removed.ts";
const TREE_NESTED_PATH: &str = "src/tree/nested.ts";
const BASE_THEME: &str = "export const color = \"base\";\n";
const BRANCH_A_THEME: &str = "export const color = \"blue\";\n";
const BRANCH_B_THEME: &str = "export const color = \"green\";\nexport const size = \"compact\";\n";
const SHARED_CONTENT: &str = "export const shared = true;\n";
const BRANCH_A_DELETED: &str = "export const removed = \"branch-a\";\n";
const BRANCH_A_TREE: &str = "export const nested = \"branch-a\";\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_neovim_branch_switch_clean_buffers() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "clean").await?;
    let daemon_manifest = sandbox_diff(&harness, &setup).await?;
    assert_manifest_mentions_theme(&daemon_manifest)?;
    assert_manifest_contains_kind(&daemon_manifest, DELETED_PATH, &["Deleted", "deleted"])?;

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

local workspace = require("agent-harbor.workspace")
local hook_manifest = nil
vim.api.nvim_create_autocmd("User", {{
  pattern = "AgentHarborRerooted",
  callback = function(args)
    if args.data then
      hook_manifest = args.data.manifest
    end
  end,
}})

workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
vim.cmd("edit " .. vim.fn.fnameescape({theme_a_json}))
local theme_buffer = vim.api.nvim_get_current_buf()
local theme_before = table.concat(vim.api.nvim_buf_get_lines(theme_buffer, 0, -1, true), "\n") .. "\n"
vim.api.nvim_win_set_cursor(0, {{ 1, 12 }})

vim.cmd("edit " .. vim.fn.fnameescape({shared_a_json}))
local shared_buffer = vim.api.nvim_get_current_buf()
local shared_before = table.concat(vim.api.nvim_buf_get_lines(shared_buffer, 0, -1, true), "\n") .. "\n"

vim.cmd("edit " .. vim.fn.fnameescape({deleted_a_json}))
local deleted_buffer = vim.api.nvim_get_current_buf()
local deleted_before = table.concat(vim.api.nvim_buf_get_lines(deleted_buffer, 0, -1, true), "\n") .. "\n"

vim.cmd("edit " .. vim.fn.fnameescape({tree_a_json}))
local tree_buffer = vim.api.nvim_get_current_buf()
local tree_before = table.concat(vim.api.nvim_buf_get_lines(tree_buffer, 0, -1, true), "\n") .. "\n"

vim.api.nvim_set_current_buf(theme_buffer)
workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})

local function buffer_text(bufnr)
  if not vim.api.nvim_buf_is_valid(bufnr) or not vim.api.nvim_buf_is_loaded(bufnr) then
    return nil
  end
  return table.concat(vim.api.nvim_buf_get_lines(bufnr, 0, -1, true), "\n") .. "\n"
end

local payload = {{
  themeBefore = theme_before,
  themeAlive = vim.api.nvim_buf_is_valid(theme_buffer),
  themeAfter = buffer_text(theme_buffer),
  themeFile = vim.api.nvim_buf_is_valid(theme_buffer) and vim.api.nvim_buf_get_name(theme_buffer) or nil,
  themeCursor = vim.api.nvim_win_get_cursor(0),
  sharedBefore = shared_before,
  sharedAlive = vim.api.nvim_buf_is_valid(shared_buffer),
  sharedAfter = buffer_text(shared_buffer),
  sharedFile = vim.api.nvim_buf_is_valid(shared_buffer) and vim.api.nvim_buf_get_name(shared_buffer) or nil,
  deletedBefore = deleted_before,
  deletedAlive = vim.api.nvim_buf_is_valid(deleted_buffer) and vim.api.nvim_buf_is_loaded(deleted_buffer),
  treeBefore = tree_before,
  treeAlive = vim.api.nvim_buf_is_valid(tree_buffer) and vim.api.nvim_buf_is_loaded(tree_buffer),
  treeAfter = buffer_text(tree_buffer),
  tabCwd = vim.fn.getcwd(0, 0),
  workspace = workspace.current_state(),
  hookManifest = hook_manifest,
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            shared_a_json = serde_json::to_string(&setup.branch_a.root.join(SHARED_PATH))?,
            deleted_a_json = serde_json::to_string(&setup.branch_a.root.join(DELETED_PATH))?,
            tree_a_json = serde_json::to_string(&setup.branch_a.root.join(TREE_NESTED_PATH))?,
        ),
        "neovim-branch-switch-clean.lua",
    )
    .await?;

    assert_eq!(
        state["themeBefore"], BRANCH_A_THEME,
        "pre-switch buffer: {state}"
    );
    assert_eq!(
        state["themeAlive"], true,
        "theme buffer should survive: {state}"
    );
    assert_eq!(
        state["themeAfter"], BRANCH_B_THEME,
        "theme should reload from branch B: {state}"
    );
    assert_eq!(
        state["themeFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "theme buffer should visit branch B path: {state}"
    );
    assert_eq!(
        state["themeCursor"][0].as_u64(),
        Some(1),
        "cursor line should survive: {state}"
    );
    assert_eq!(
        state["themeCursor"][1].as_u64(),
        Some(12),
        "cursor column should survive: {state}"
    );
    assert_eq!(
        state["sharedBefore"], SHARED_CONTENT,
        "shared precondition: {state}"
    );
    assert_eq!(
        state["sharedAlive"], true,
        "shared buffer should survive: {state}"
    );
    assert_eq!(
        state["sharedAfter"], SHARED_CONTENT,
        "shared content should remain: {state}"
    );
    assert_eq!(
        state["sharedFile"].as_str(),
        Some(setup.branch_b.root.join(SHARED_PATH).to_string_lossy().as_ref()),
        "shared buffer should retarget to branch B: {state}"
    );
    assert_eq!(
        state["deletedBefore"], BRANCH_A_DELETED,
        "deleted precondition: {state}"
    );
    assert!(
        !state["deletedAlive"].as_bool().unwrap_or(false),
        "deleted manifest entry should kill the old clean buffer: {state}"
    );
    assert_eq!(
        state["treeBefore"], BRANCH_A_TREE,
        "tree-replaced precondition: {state}"
    );
    assert!(
        !state["treeAlive"].as_bool().unwrap_or(false),
        "missing target should not leave old branch bytes visible: {state}"
    );
    assert_eq!(
        state["tabCwd"].as_str(),
        Some(setup.branch_b.root.to_string_lossy().as_ref()),
        "tab cwd should move to branch B root: {state}"
    );
    assert_eq!(
        state["workspace"]["branchId"].as_str(),
        Some(setup.branch_b.id.as_str()),
        "workspace state should use daemon branch id: {state}"
    );
    assert!(
        !state["themeAfter"].as_str().unwrap_or_default().contains("blue"),
        "old branch bytes must not remain visible: {state}"
    );
    assert_manifest_mentions_theme(&state["hookManifest"])?;
    assert_manifest_contains_kind(
        &state["hookManifest"],
        DELETED_PATH,
        &["Deleted", "deleted"],
    )?;

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_neovim_branch_switch_modified_prompt() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "modified").await?;
    let dirty = "export const color = \"dirty-blue\";\nexport const unsaved = true;\n";
    let dirty_hash = sha256_hex(dirty.as_bytes());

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
  workspace = {{
    on_switch_modified = "prompt",
  }},
}})

local workspace = require("agent-harbor.workspace")
local prompt_opened = false
workspace.prompt_function = function()
  prompt_opened = true
  return "stash"
end

workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
vim.cmd("edit " .. vim.fn.fnameescape({theme_a_json}))
local theme_buffer = vim.api.nvim_get_current_buf()
vim.api.nvim_buf_set_lines(theme_buffer, 0, -1, false, vim.split({dirty_json}, "\n", {{ plain = true }}))
if vim.api.nvim_buf_get_lines(theme_buffer, -2, -1, false)[1] == "" then
  vim.api.nvim_buf_set_lines(theme_buffer, -2, -1, false, {{}})
end
vim.bo[theme_buffer].modified = true

workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})
local after_switch = table.concat(vim.api.nvim_buf_get_lines(theme_buffer, 0, -1, true), "\n") .. "\n"
local after_switch_file = vim.api.nvim_buf_get_name(theme_buffer)
local prompt_state = workspace.test_state().prompt

workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
local restored = table.concat(vim.api.nvim_buf_get_lines(theme_buffer, 0, -1, true), "\n") .. "\n"
local payload = {{
  promptOpened = prompt_opened,
  promptVisible = prompt_state.visible,
  promptText = prompt_state.text,
  afterSwitch = after_switch,
  afterSwitchFile = after_switch_file,
  restored = restored,
  restoredFile = vim.api.nvim_buf_get_name(theme_buffer),
  restoredModified = vim.bo[theme_buffer].modified,
  nvimPid = vim.uv.os_getpid(),
  workspace = workspace.current_state(),
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            dirty_json = serde_json::to_string(dirty)?,
        ),
        "neovim-branch-switch-modified.lua",
    )
    .await?;

    assert_eq!(
        state["promptOpened"], true,
        "prompt hook should run: {state}"
    );
    assert_eq!(
        state["promptVisible"], true,
        "floating prompt should open: {state}"
    );
    assert!(
        state["promptText"].as_str().unwrap_or_default().contains("stash and switch"),
        "prompt should expose stash-and-switch action: {state}"
    );
    assert_eq!(
        state["afterSwitch"], BRANCH_B_THEME,
        "switch should retarget after stash: {state}"
    );
    assert_eq!(
        state["afterSwitchFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "dirty buffer should move to branch B path after stashing: {state}"
    );

    let nvim_pid =
        state["nvimPid"].as_u64().context("Neovim response did not include nvimPid")? as u32;
    let stashed = get_stash(&harness, &setup.task_a.task_id, nvim_pid, THEME_PATH).await?;
    assert_eq!(
        sha256_hex(&stashed),
        dirty_hash,
        "daemon stash should preserve dirty bytes"
    );
    assert_eq!(
        sha256_hex(state["restored"].as_str().unwrap_or_default().as_bytes()),
        dirty_hash,
        "switching back should restore exact dirty content hash: {state}"
    );
    assert_eq!(
        state["restoredFile"].as_str(),
        Some(setup.branch_a.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "switching back should restore branch A visited path: {state}"
    );
    assert_eq!(
        state["restoredModified"], true,
        "restored stash should remain dirty: {state}"
    );
    assert_eq!(
        state["workspace"]["branchId"].as_str(),
        Some(setup.branch_a.id.as_str()),
        "workspace state should switch back to branch A: {state}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_neovim_lsp_didchange_emitted() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "lsp").await?;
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

local workspace = require("agent-harbor.workspace")
local hook_manifest = nil
vim.api.nvim_create_autocmd("User", {{
  pattern = "AgentHarborRerooted",
  callback = function(args)
    if args.data then
      hook_manifest = args.data.manifest
    end
  end,
}})

workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
vim.cmd("edit " .. vim.fn.fnameescape({theme_a_json}))
local bufnr = vim.api.nvim_get_current_buf()
local lsp_messages = {{}}
local next_id = 0
local client_id = vim.lsp.start({{
  name = "agent-harbor-fake-lsp",
  root_dir = {root_a_json},
  cmd = function()
    return {{
      request = function(method, _params, callback)
        next_id = next_id + 1
        if method == "initialize" then
          callback(nil, {{ capabilities = {{ workspace = {{ didChangeWatchedFiles = {{ dynamicRegistration = false }} }} }} }})
        else
          callback(nil, nil)
        end
        return true, next_id
      end,
      notify = function(method, params)
        table.insert(lsp_messages, {{ method = method, params = params }})
        return true
      end,
      is_closing = function()
        return false
      end,
      terminate = function() end,
    }}
  end,
}}, {{ bufnr = bufnr }})
if not client_id then
  error("failed to start fake LSP client")
end
vim.wait(1000, function()
  return #vim.lsp.get_clients({{ bufnr = bufnr }}) > 0
end, 20)
local attached_client_count_before = #vim.lsp.get_clients({{ bufnr = bufnr }})

workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})
local did_change = {{}}
for _, message in ipairs(lsp_messages) do
  if message.method == "workspace/didChangeWatchedFiles" then
    table.insert(did_change, message)
  end
end
local payload = {{
  hookManifest = hook_manifest,
  didChange = did_change,
  attachedClientCountBefore = attached_client_count_before,
  workspace = workspace.current_state(),
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            root_a_json = serde_json::to_string(&setup.branch_a.root)?,
        ),
        "neovim-branch-switch-lsp.lua",
    )
    .await?;

    assert!(
        state["attachedClientCountBefore"].as_u64().unwrap_or_default() > 0,
        "fake LSP client should be attached: {state}"
    );
    let messages = state["didChange"].as_array().context("didChange should be an array")?;
    assert_eq!(
        messages.len(),
        1,
        "one didChangeWatchedFiles notification expected: {state}"
    );
    let changes = messages[0]["params"]["changes"]
        .as_array()
        .context("didChange params.changes should be an array")?;
    assert_manifest_mentions_theme(&state["hookManifest"])?;
    assert_eq!(
        changes.len(),
        state["hookManifest"]["changes"]
            .as_array()
            .context("manifest changes should be an array")?
            .len(),
        "LSP changes should match manifest cardinality: {state}"
    );
    assert!(
        changes.iter().any(|change| {
            change["uri"].as_str().is_some_and(|uri| uri.ends_with("/src/theme.ts"))
                && change["type"].as_u64() == Some(2)
        }),
        "LSP notification should include modified theme.ts: {state}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    session_id: String,
}

#[derive(Debug)]
struct BranchInfo {
    id: String,
    root: PathBuf,
}

#[derive(Debug)]
struct BranchPair {
    task_a: PostedTask,
    task_b: PostedTask,
    branch_a: BranchInfo,
    branch_b: BranchInfo,
}

async fn setup_branch_pair(harness: &ScenarioHarness, name: &str) -> Result<BranchPair> {
    let root = prepare_workspace_root(name)?;
    let root_a = root.join("branch-switch-a");
    let root_b = root.join("branch-switch-b");
    seed_workspace(&root_a, BASE_THEME)?;
    seed_workspace(&root_b, BASE_THEME)?;

    let task_a = post_task(harness, "Branch A theme", &root_a).await?;
    let task_b = post_task(harness, "Branch B theme", &root_b).await?;

    let base_a = create_snapshot(harness, &root_a, &task_a.session_id, None, "base-a").await?;
    let branch_a = create_branch(harness, &base_a, &task_a.session_id, "branch-switch-a").await?;
    std::fs::write(root_a.join(THEME_PATH), BRANCH_A_THEME)?;
    std::fs::write(root_a.join(DELETED_PATH), BRANCH_A_DELETED)?;
    std::fs::write(root_a.join(TREE_NESTED_PATH), BRANCH_A_TREE)?;
    create_snapshot(
        harness,
        &root_a,
        &task_a.session_id,
        Some(&branch_a.id),
        "branch-a-head",
    )
    .await?;

    let base_b = create_snapshot(harness, &root_b, &task_b.session_id, None, "base-b").await?;
    let branch_b = create_branch(harness, &base_b, &task_b.session_id, "branch-switch-b").await?;
    std::fs::write(root_b.join(THEME_PATH), BRANCH_B_THEME)?;
    std::fs::remove_dir_all(root_b.join("src/tree"))?;
    std::fs::create_dir_all(root_b.join("src/tree"))?;
    create_snapshot(
        harness,
        &root_b,
        &task_b.session_id,
        Some(&branch_b.id),
        "branch-b-head",
    )
    .await?;

    Ok(BranchPair {
        task_a,
        task_b,
        branch_a: BranchInfo {
            id: branch_a.id,
            root: root_a,
        },
        branch_b: BranchInfo {
            id: branch_b.id,
            root: root_b,
        },
    })
}

#[derive(Debug)]
struct CreatedBranch {
    id: String,
}

async fn post_task(harness: &ScenarioHarness, title: &str, workspace: &Path) -> Result<PostedTask> {
    let body = json!({
        "prompt": format!("Editor M16 branch switch setup: {title}"),
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "model": "test-model",
            "count": 1,
            "acpStdioLaunchCommand": {
                "binary": "/bin/true",
                "args": []
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "labels": {
            "agentHarborTaskTitle": title,
            "agentHarbor.taskTitle": title
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    let task_id = value["task_id"]
        .as_str()
        .context("task response did not include task_id")?
        .to_owned();
    let session_id = value["session_ids"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .context("task response did not include a startup session id")?
        .to_owned();
    Ok(PostedTask {
        task_id,
        session_id,
    })
}

async fn create_snapshot(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
    branch_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let body = json!({
        "workspacePath": workspace,
        "sessionId": session_id,
        "branchId": branch_id,
        "name": name,
    });
    let value = post_json(harness, "/api/v1/snapshots", &body).await?;
    value["id"]
        .as_str()
        .map(ToOwned::to_owned)
        .context("snapshot response did not include id")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<CreatedBranch> {
    let body = json!({
        "fromSnapshot": snapshot_id,
        "sessionId": session_id,
        "name": name,
    });
    let value = post_json(harness, "/api/v1/branches", &body).await?;
    Ok(CreatedBranch {
        id: value["id"].as_str().context("branch response did not include id")?.to_owned(),
    })
}

async fn sandbox_diff(harness: &ScenarioHarness, setup: &BranchPair) -> Result<Value> {
    let client = http_client()?;
    let url = format!(
        "{}/api/v1/sessions/{}/sandbox-diff?from={}&to={}",
        harness.daemon_base_url(),
        setup.task_b.task_id,
        setup.branch_a.id,
        setup.branch_b.id
    );
    let response = client.post(url).send().await.context("POST sandbox-diff")?;
    parse_response(response).await
}

async fn get_stash(
    harness: &ScenarioHarness,
    task_id: &str,
    editor_pid: u32,
    path: &str,
) -> Result<Vec<u8>> {
    let client = http_client()?;
    let url = reqwest::Url::parse_with_params(
        &format!(
            "{}/api/v1/sessions/{task_id}/stash",
            harness.daemon_base_url()
        ),
        &[
            ("editor_pid", editor_pid.to_string()),
            ("path", path.to_string()),
        ],
    )?;
    let response = client.get(url).send().await.context("GET stash")?;
    let status = response.status();
    let bytes = response.bytes().await.context("reading stash bytes")?.to_vec();
    if !status.is_success() {
        bail!(
            "GET stash failed with {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    Ok(bytes)
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    parse_response(response).await
}

async fn parse_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await.context("reading response body")?;
    if !status.is_success() {
        bail!("request failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing response JSON: {text}"))
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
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
    let log = harness.evidence_dir().join(script_name.replace(".lua", ".log"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )
    .with_context(|| format!("writing Neovim script {}", script.display()))?;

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
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))?;

    if !output.status.success() {
        bail!(
            "Neovim exited with status {}; log: {} ({} bytes)",
            output.status,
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

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn seed_workspace(root: &Path, theme: &str) -> Result<()> {
    std::fs::create_dir_all(root.join("src/tree"))
        .with_context(|| format!("creating {}", root.display()))?;
    std::fs::write(root.join(THEME_PATH), theme)?;
    std::fs::write(root.join(SHARED_PATH), SHARED_CONTENT)?;
    std::fs::write(
        root.join(TREE_NESTED_PATH),
        "export const nested = \"base\";\n",
    )?;
    Ok(())
}

fn prepare_workspace_root(name: &str) -> Result<PathBuf> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(16).collect::<String>(),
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
    let root = PathBuf::from(runtime_dir).join("ah3").join("m16").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root).with_context(|| format!("removing {}", root.display()))?;
    }
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    Ok(root)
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

fn assert_manifest_mentions_theme(manifest: &Value) -> Result<()> {
    assert_manifest_contains_kind(
        manifest,
        THEME_PATH,
        &["Modified", "modified", "tree-replaced", "TreeReplaced"],
    )
    .with_context(|| format!("manifest did not include modified {THEME_PATH}: {manifest}"))
}

fn assert_manifest_contains_kind(manifest: &Value, path: &str, kinds: &[&str]) -> Result<()> {
    let changes = manifest["changes"].as_array().context("manifest changes[] missing")?;
    let has_entry = changes.iter().any(|change| {
        change["path"].as_str() == Some(path)
            && change["kind"].as_str().is_some_and(|kind| kinds.contains(&kind))
    });
    if !has_entry {
        bail!("manifest did not include {path} with kind in {kinds:?}: {manifest}");
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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
