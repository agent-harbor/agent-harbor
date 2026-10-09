// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::fs::File;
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
const BASE_THEME: &str = "export const color = \"base\";\n";
const BRANCH_A_THEME: &str = "export const color = \"blue\";\n";
const BRANCH_B_THEME: &str = "export const color = \"green\";\nexport const size = \"compact\";\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn e2e_neovim_sandboxed_retarget() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "neovim-sandboxed").await?;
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
    probe_timeout_ms = 5000,
    auto_start = false,
  }},
  workspace = {{
    on_switch_modified = "prompt",
  }},
}})

local panel = require("agent-harbor.panel")
local workspace = require("agent-harbor.workspace")
local hook_manifest = nil
local prompt_opened = false
local lsp_messages = {{}}
workspace.prompt_function = function()
  prompt_opened = true
  return "stash"
end
vim.api.nvim_create_autocmd("User", {{
  pattern = "AgentHarborRerooted",
  callback = function(args)
    if args.data then
      hook_manifest = args.data.manifest
    end
  end,
}})

panel.refresh()
workspace.focus({task_a_json}, {{ branch_id = {branch_a_json} }})
panel.state.selected_task_id = {task_a_json}
vim.cmd("edit " .. vim.fn.fnameescape({theme_a_json}))
local theme_buffer = vim.api.nvim_get_current_buf()
vim.api.nvim_buf_set_lines(theme_buffer, 0, -1, false, vim.split({dirty_json}, "\n", {{ plain = true }}))
if vim.api.nvim_buf_get_lines(theme_buffer, -2, -1, false)[1] == "" then
  vim.api.nvim_buf_set_lines(theme_buffer, -2, -1, false, {{}})
end
vim.bo[theme_buffer].modified = true

local watch_handle = workspace.watch({theme_a_json}, function() end)
local next_id = 0
local client_id = vim.lsp.start({{
  name = "agent-harbor-m38-fake-lsp",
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
}}, {{ bufnr = theme_buffer }})
if not client_id then
  error("failed to start fake LSP client")
end
vim.wait(1000, function()
  return #vim.lsp.get_clients({{ bufnr = theme_buffer }}) > 0
end, 20)

panel.state.selected_task_id = {task_b_json}
workspace.focus({task_b_json}, {{ branch_id = {branch_b_json} }})

local function buffer_text(bufnr)
  if not vim.api.nvim_buf_is_valid(bufnr) or not vim.api.nvim_buf_is_loaded(bufnr) then
    return nil
  end
  return table.concat(vim.api.nvim_buf_get_lines(bufnr, 0, -1, true), "\n") .. "\n"
end
local did_change = {{}}
for _, message in ipairs(lsp_messages) do
  if message.method == "workspace/didChangeWatchedFiles" then
    table.insert(did_change, message)
  end
end
local statusline = ah.statusline()
local panel_state = panel.side_panel_state()
local workspace_state = workspace.current_state()
local payload = {{
  promptOpened = prompt_opened,
  themeAlive = vim.api.nvim_buf_is_valid(theme_buffer),
  themeAfter = buffer_text(theme_buffer),
  themeFile = vim.api.nvim_buf_is_valid(theme_buffer) and vim.api.nvim_buf_get_name(theme_buffer) or nil,
  statusline = statusline,
  panelState = panel_state,
  workspace = workspace_state,
  hookManifest = hook_manifest,
  didChange = did_change,
  watchHandleCreated = watch_handle ~= nil,
  nvimPid = vim.uv.os_getpid(),
}}
panel.stop_refresh()
if watch_handle and not watch_handle:is_closing() then
  watch_handle:stop()
  watch_handle:close()
end
vim.lsp.stop_client(client_id, true)
require("agent-harbor.daemon").stop_monitor()
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            root_a_json = serde_json::to_string(&setup.branch_a.root)?,
            dirty_json = serde_json::to_string(dirty)?,
        ),
        "neovim-sandboxed-retarget.lua",
    )
    .await?;

    assert_eq!(
        state["promptOpened"], true,
        "dirty-buffer prompt should run: {state}"
    );
    assert_eq!(
        state["themeAlive"], true,
        "theme buffer should survive: {state}"
    );
    assert_eq!(
        state["themeAfter"], BRANCH_B_THEME,
        "manifest fallback should refresh buffer from branch B: {state}"
    );
    assert!(
        state["statusline"].as_str().unwrap_or_default().contains("sandboxed"),
        "Neovim statusline should indicate sandboxed mode: {state}"
    );
    assert_eq!(
        state["workspace"]["taskId"].as_str(),
        Some(setup.task_b.task_id.as_str()),
        "workspace switch should focus task B: {state}"
    );
    assert_eq!(
        state["workspace"]["sandboxed"], true,
        "workspace state should expose AH_SANDBOXED=1: {state}"
    );
    assert_eq!(
        state["workspace"]["retargetCallCount"].as_u64().unwrap_or_default(),
        0,
        "sandboxed switch must use sandbox-diff without retired retarget calls: {state}"
    );
    assert_eq!(
        state["watchHandleCreated"], true,
        "test should create a real Neovim fs_event watch: {state}"
    );
    assert!(
        state["workspace"]["watchCycleCount"].as_u64().unwrap_or_default() >= 1,
        "reroot should cycle Neovim fs_event watcher state: {state}"
    );
    assert_manifest_mentions_theme(&state["hookManifest"])?;
    assert_lsp_did_change(&state)?;
    assert_retarget_truthful(&state, &setup)?;

    let nvim_pid =
        state["nvimPid"].as_u64().context("Neovim response did not include nvimPid")? as u32;
    let stashed = get_stash(&harness, &setup.task_a.task_id, nvim_pid, THEME_PATH).await?;
    assert_eq!(
        sha256_hex(&stashed),
        dirty_hash,
        "daemon stash should contain exact dirty bytes"
    );

    harness.shutdown().await?;
    Ok(())
}

fn assert_lsp_did_change(state: &Value) -> Result<()> {
    let messages = state["didChange"].as_array().context("didChange should be an array")?;
    assert_eq!(
        messages.len(),
        1,
        "one didChangeWatchedFiles notification expected: {state}"
    );
    let changes = messages[0]["params"]["changes"]
        .as_array()
        .context("didChange params.changes should be an array")?;
    assert!(
        changes.iter().any(|change| {
            change["uri"].as_str().is_some_and(|uri| uri.ends_with("/src/theme.ts"))
                && change["type"].as_u64() == Some(2)
        }),
        "LSP notification should include modified theme.ts: {state}"
    );
    Ok(())
}

fn assert_retarget_truthful(state: &Value, setup: &BranchPair) -> Result<()> {
    let retarget = &state["workspace"]["lastRetarget"];
    assert_eq!(
        retarget["toBranchId"].as_str(),
        Some(setup.branch_b.id.as_str()),
        "retarget diagnostics should identify branch B: {state}"
    );
    assert_eq!(retarget["status"].as_str(), Some("not-requested"));
    assert_eq!(retarget["retargeted"], false);
    assert_eq!(retarget["fallback"], false);
    assert_eq!(retarget["action"].as_str(), Some("sandbox-diff"));
    assert_eq!(
        state["themeFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "sandbox-diff should refresh buffer path to branch B: {state}"
    );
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

    let task_a = post_task(harness, "M38 Neovim branch A", &root_a).await?;
    let task_b = post_task(harness, "M38 Neovim branch B", &root_b).await?;

    let base_a = create_snapshot(harness, &root_a, &task_a.session_id, None, "base-a").await?;
    let branch_a = create_branch(harness, &base_a, &task_a.session_id, "m38-neovim-a").await?;
    std::fs::write(root_a.join(THEME_PATH), BRANCH_A_THEME)?;
    create_snapshot(
        harness,
        &root_a,
        &task_a.session_id,
        Some(&branch_a.id),
        "branch-a-head",
    )
    .await?;

    let base_b = create_snapshot(harness, &root_b, &task_b.session_id, None, "base-b").await?;
    let branch_b = create_branch(harness, &base_b, &task_b.session_id, "m38-neovim-b").await?;
    std::fs::write(root_b.join(THEME_PATH), BRANCH_B_THEME)?;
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
        "prompt": format!("Editor M38 sandboxed retarget setup: {title}"),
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
                "binary": "true",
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
    let tmp_dir = repo.join(".tmp").join("t");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let script = harness.evidence_dir().join(script_name);
    let log = harness.evidence_dir().join(script_name.replace(".lua", ".log"));
    let stdout_log = harness.evidence_dir().join(script_name.replace(".lua", ".stdout"));
    let stderr_log = harness.evidence_dir().join(script_name.replace(".lua", ".stderr"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )
    .with_context(|| format!("writing Neovim script {}", script.display()))?;

    let mut child = Command::new("nvim")
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("AH_SANDBOXED", "1")
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::from(File::create(&stdout_log).with_context(
            || format!("creating {}", stdout_log.display()),
        )?))
        .stderr(Stdio::from(File::create(&stderr_log).with_context(
            || format!("creating {}", stderr_log.display()),
        )?))
        .spawn()
        .context("running Neovim headless harness")?;

    let timeout = Duration::from_secs(90);
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => status.context("waiting for Neovim headless harness")?,
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_log).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
            write_neovim_log(
                &log,
                &script,
                &format!("timed out after {timeout:?}"),
                &stdout,
                &stderr,
            )?;
            bail!(
                "Neovim timed out after {:?}; log: {} ({} bytes){}{}",
                timeout,
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0),
                ide_e2e_harness::editor_output_excerpt("Neovim stderr", &stderr),
                ide_e2e_harness::editor_output_excerpt("Neovim stdout", &stdout)
            );
        }
    };

    let stdout = std::fs::read_to_string(&stdout_log).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
    write_neovim_log(&log, &script, &status.to_string(), &stdout, &stderr)?;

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
    script: &Path,
    status: &str,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    std::fs::write(
        log,
        format!(
            "status: {status}\nscript: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            script.display(),
        ),
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn seed_workspace(root: &Path, theme: &str) -> Result<()> {
    std::fs::create_dir_all(root.join("src"))
        .with_context(|| format!("creating {}", root.display()))?;
    std::fs::write(root.join(THEME_PATH), theme)?;
    Ok(())
}

fn prepare_workspace_root(name: &str) -> Result<PathBuf> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(16).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let root = repo_root()?.join(".tmp").join("t").join("m38-nvim").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root).with_context(|| format!("removing {}", root.display()))?;
    }
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    Ok(root)
}

fn configure_short_socket_dir() -> Result<()> {
    let socket_dir = repo_root()?.join(".tmp").join("t").join("ahs");
    std::fs::create_dir_all(&socket_dir)
        .with_context(|| format!("creating {}", socket_dir.display()))?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn assert_manifest_mentions_theme(manifest: &Value) -> Result<()> {
    let changes = manifest["changes"].as_array().context("manifest changes[] missing")?;
    let has_entry = changes.iter().any(|change| {
        change["path"].as_str() == Some(THEME_PATH)
            && change["kind"].as_str().is_some_and(|kind| {
                matches!(
                    kind,
                    "Modified" | "modified" | "tree-replaced" | "TreeReplaced"
                )
            })
    });
    if !has_entry {
        bail!("manifest did not include modified {THEME_PATH}: {manifest}");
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
