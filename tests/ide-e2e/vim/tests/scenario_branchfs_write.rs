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
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const FILE_PATH: &str = "src/editable.txt";
const INITIAL: &str = "neovim branchfs initial\n";
const SAVED: &str = "neovim branchfs saved\n";
const EXTERNAL: &str = "neovim branchfs external winner\n";
const STALE: &str = "neovim branchfs stale loser\n";
const TREE_CONTENT: &str = "tree content from Neovim\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_neovim_branchfs_write_round_trip() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let setup = setup_branch(&harness, "neovim-round-trip").await?;
    let uri = format!("agent-harbor://branch/{}/{}", setup.branch_id, FILE_PATH);

    let state = run_neovim_json(
        &harness,
        &format!(
            r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{ poll_interval_ms = 100, probe_timeout_ms = 1000, auto_start = false }},
}})
local rest = require("agent-harbor.rest")
local uri = {uri_json}
vim.cmd("edit " .. vim.fn.fnameescape(uri))
local initial = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, true), "\n") .. "\n"
vim.api.nvim_buf_set_lines(0, 0, -1, false, vim.split({saved_json}, "\n", {{ plain = true, trimempty = true }}))
vim.cmd("write")
local after_save = {{
  modified = vim.bo.modified,
  expectedHead = vim.b.agent_harbor_branchfs_expected_head,
}}
vim.cmd("bdelete!")
vim.cmd("edit " .. vim.fn.fnameescape(uri))
local reopened = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, true), "\n") .. "\n"
rest.write_branch_file(require("agent-harbor.daemon").endpoint, {branch_json}, {path_json}, {external_json}, {{ timeout_ms = 3000 }})
vim.api.nvim_buf_set_lines(0, 0, -1, false, vim.split({stale_json}, "\n", {{ plain = true, trimempty = true }}))
local ok, err = pcall(function()
  vim.cmd("write")
end)
local payload = {{
  initial = initial,
  afterSave = after_save,
  reopened = reopened,
  conflict = {{
    ok = ok,
    error = tostring(err),
    modified = vim.bo.modified,
  }},
  bufferTextAfterConflict = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, true), "\n") .. "\n",
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
vim.cmd("quitall!")
"#,
            uri_json = serde_json::to_string(&uri)?,
            branch_json = serde_json::to_string(&setup.branch_id)?,
            path_json = serde_json::to_string(FILE_PATH)?,
            saved_json = serde_json::to_string(SAVED)?,
            external_json = serde_json::to_string(EXTERNAL)?,
            stale_json = serde_json::to_string(STALE)?,
        ),
        "neovim-branchfs-write.lua",
    )
    .await?;

    assert_eq!(state["initial"].as_str(), Some(INITIAL), "{state}");
    assert_eq!(state["afterSave"]["modified"], false, "{state}");
    assert_eq!(state["reopened"].as_str(), Some(SAVED), "{state}");
    assert_eq!(state["conflict"]["ok"], false, "{state}");
    let error = state["conflict"]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("currentHead") && error.contains("expectedHead"),
        "Neovim stale write should surface exact head evidence: {state}"
    );
    assert_eq!(state["conflict"]["modified"], true, "{state}");
    assert_eq!(
        state["bufferTextAfterConflict"].as_str(),
        Some(STALE),
        "{state}"
    );
    assert_eq!(
        read_branch_file(&harness, &setup.branch_id, FILE_PATH).await?,
        EXTERNAL.as_bytes()
    );
    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_neovim_branchfs_tree_operations() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let setup = setup_branch(&harness, "neovim-tree").await?;
    let root_uri = format!("agent-harbor://branch/{}/", setup.branch_id);
    let dir_uri = format!("agent-harbor://branch/{}/src/generated", setup.branch_id);
    let file_uri = format!("{dir_uri}/note.txt");
    let renamed_uri = format!("agent-harbor://branch/{}/src/renamed.txt", setup.branch_id);
    let copy_uri = format!("agent-harbor://branch/{}/src/copied.txt", setup.branch_id);
    let base_uri = format!("agent-harbor://base/{}/{}", setup.branch_id, FILE_PATH);

    let state = run_neovim_json(
        &harness,
        &format!(
            r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{ poll_interval_ms = 100, probe_timeout_ms = 1000, auto_start = false }},
}})
local branchfs = require("agent-harbor.branchfs")
local root = {root_json}
local dir = {dir_json}
local file = {file_json}
local renamed = {renamed_json}
local copy = {copy_json}
local base = {base_json}
vim.cmd("AgentHarborBranchFsMkdir " .. vim.fn.fnameescape(dir))
vim.cmd("edit " .. vim.fn.fnameescape(file))
vim.api.nvim_buf_set_lines(0, 0, -1, false, vim.split({tree_json}, "\n", {{ plain = true, trimempty = true }}))
vim.cmd("write")
local listing = branchfs.listdir(root)
vim.cmd("AgentHarborBranchFsRename " .. vim.fn.fnameescape(file) .. " " .. vim.fn.fnameescape(renamed))
vim.cmd("AgentHarborBranchFsCopy! " .. vim.fn.fnameescape(renamed) .. " " .. vim.fn.fnameescape(copy))
local copy_buf = vim.api.nvim_create_buf(false, true)
local copied = branchfs.read(copy, copy_buf)
local copied_bytes = table.concat(vim.api.nvim_buf_get_lines(copy_buf, 0, -1, true), "\n") .. "\n"
vim.cmd("AgentHarborBranchFsDelete " .. vim.fn.fnameescape(renamed))
vim.cmd("AgentHarborBranchFsDelete " .. vim.fn.fnameescape(copy))
vim.cmd("AgentHarborBranchFsDelete " .. vim.fn.fnameescape(dir))
local src_after_delete = branchfs.listdir(root .. "src/")
local ok_base, err_base = pcall(function()
  vim.cmd("edit " .. vim.fn.fnameescape(base))
  vim.bo.modifiable = true
  vim.bo.readonly = false
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "nope" }})
  branchfs.write(base, 0)
end)
local payload = {{
  listing = listing,
  copied = copied,
  copiedBytes = copied_bytes,
  srcAfterDelete = src_after_delete,
  dirExistsAfterDelete = pcall(function() branchfs.listdir(dir) end),
  readonly = {{
    ok = ok_base,
    error = tostring(err_base),
    modified = vim.bo.modified,
  }},
}}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
vim.cmd("quitall!")
"#,
            root_json = serde_json::to_string(&root_uri)?,
            dir_json = serde_json::to_string(&dir_uri)?,
            file_json = serde_json::to_string(&file_uri)?,
            renamed_json = serde_json::to_string(&renamed_uri)?,
            copy_json = serde_json::to_string(&copy_uri)?,
            base_json = serde_json::to_string(&base_uri)?,
            tree_json = serde_json::to_string(TREE_CONTENT)?,
        ),
        "neovim-branchfs-tree.lua",
    )
    .await?;

    assert!(
        strings(&state["listing"])?.iter().any(|item| item == "src"),
        "BranchFS listdir should include src: {state}"
    );
    assert_eq!(state["copied"]["writable"], true, "{state}");
    assert_eq!(state["copiedBytes"].as_str(), Some(TREE_CONTENT), "{state}");
    let src_after_delete = strings(&state["srcAfterDelete"])?;
    assert!(
        !src_after_delete
            .iter()
            .any(|item| item == "renamed.txt" || item == "copied.txt" || item == "generated"),
        "deleted BranchFS paths should be absent from src listing: {state}"
    );
    assert_eq!(state["dirExistsAfterDelete"], false, "{state}");
    assert_eq!(state["readonly"]["ok"], false, "{state}");
    assert!(
        state["readonly"]["error"].as_str().unwrap_or_default().contains("read-only"),
        "Neovim base URI writes must be rejected as read-only: {state}"
    );
    assert_eq!(
        read_branch_file(&harness, &setup.branch_id, FILE_PATH).await?,
        INITIAL.as_bytes(),
        "read-only base write attempt must not alter branch head file"
    );

    harness.shutdown().await?;
    Ok(())
}

struct BranchSetup {
    branch_id: String,
}

async fn setup_branch(harness: &ScenarioHarness, name: &str) -> Result<BranchSetup> {
    let root = workspace_root(name)?;
    std::fs::create_dir_all(root.join("src"))?;
    std::fs::write(root.join(FILE_PATH), INITIAL)?;
    let task = post_task(harness, name, &root).await?;
    let base = create_snapshot(harness, &root, &task.session_id, None, "base").await?;
    let branch_id = create_branch(harness, &base, &task.session_id, name).await?;
    Ok(BranchSetup { branch_id })
}

struct PostedTask {
    session_id: String,
}

async fn post_task(harness: &ScenarioHarness, title: &str, workspace: &Path) -> Result<PostedTask> {
    let body = json!({
        "prompt": format!("Editor M51 BranchFS setup: {title}"),
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "model": "test-model",
            "count": 1,
            "acpStdioLaunchCommand": { "binary": "/bin/true", "args": [] }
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
    Ok(PostedTask {
        session_id: value["session_ids"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .context("task response did not include a startup session id")?
            .to_owned(),
    })
}

async fn create_snapshot(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
    branch_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let value = post_json(
        harness,
        "/api/v1/snapshots",
        &json!({
            "workspacePath": workspace,
            "sessionId": session_id,
            "branchId": branch_id,
            "name": name,
        }),
    )
    .await?;
    value["id"].as_str().map(ToOwned::to_owned).context("snapshot id")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<String> {
    let value = post_json(
        harness,
        "/api/v1/branches",
        &json!({
            "fromSnapshot": snapshot_id,
            "sessionId": session_id,
            "name": name,
        }),
    )
    .await?;
    value["id"].as_str().map(ToOwned::to_owned).context("branch id")
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let response = http_client()?
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await?;
    parse_response(response).await
}

async fn read_branch_file(
    harness: &ScenarioHarness,
    branch_id: &str,
    path: &str,
) -> Result<Vec<u8>> {
    let response = http_client()?
        .get(format!(
            "{}/api/v1/branches/{}/files/{}",
            harness.daemon_base_url(),
            branch_id,
            urlencoding::encode(path)
        ))
        .send()
        .await?;
    let status = response.status();
    let bytes = response.bytes().await?.to_vec();
    if !status.is_success() {
        bail!(
            "GET branch file failed with {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    Ok(bytes)
}

async fn parse_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await?;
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
    std::fs::create_dir_all(&tmp_dir)?;
    let script = harness.evidence_dir().join(script_name);
    let log = harness.evidence_dir().join(format!("{script_name}.log"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )?;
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
        .context("running Neovim BranchFS harness")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    std::fs::write(
        &log,
        format!(
            "status: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        ),
    )?;
    if !output.status.success() {
        bail!(
            "Neovim exited with status {}; log: {} ({} bytes)",
            output.status,
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}"))
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn strings(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("value is not an array")?
        .iter()
        .map(|item| item.as_str().map(ToOwned::to_owned).context("array item is not a string"))
        .collect()
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn workspace_root(name: &str) -> Result<PathBuf> {
    let path = repo_root()?.join(".tmp").join("m51-neovim").join(format!(
        "{}-{}-{}",
        name,
        std::process::id(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}
