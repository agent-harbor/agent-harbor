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
const INITIAL: &str = "emacs branchfs initial\n";
const SAVED: &str = "emacs branchfs saved\n";
const EXTERNAL: &str = "emacs branchfs external winner\n";
const STALE: &str = "emacs branchfs stale loser\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_emacs_branchfs_write_round_trip() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let setup = setup_branch(&harness, "emacs-round-trip").await?;
    let uri = format!("agent-harbor://branch/{}/{}", setup.branch_id, FILE_PATH);

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor)
  (agent-harbor-daemon-refresh)
  (let* ((uri {uri_json})
         (initial nil)
         (after-save nil)
         (reopened nil)
         (before-stale nil)
         (conflict nil))
    (find-file uri)
    (setq initial (buffer-substring-no-properties (point-min) (point-max)))
    (erase-buffer)
    (insert {saved_json})
    (save-buffer)
    (setq after-save `((modified . ,(if (buffer-modified-p) t :json-false))
                       (expectedHead . ,agent-harbor-branchfs-expected-head)))
    (kill-buffer)
    (find-file uri)
    (setq reopened (buffer-substring-no-properties (point-min) (point-max)))
    (agent-harbor-rest-write-branch-file {branch_json} {path_json} {external_json})
    (setq before-stale `((buffer . ,(buffer-name))
                         (uri . ,agent-harbor-branchfs-uri)
                         (expectedHead . ,agent-harbor-branchfs-expected-head)
                         (modified . ,(if (buffer-modified-p) t :json-false))))
    (erase-buffer)
    (insert {stale_json})
    (condition-case err
        (progn
          (save-buffer)
          (setq conflict `((ok . t) (error . nil))))
      (error
       (setq conflict `((ok . :json-false)
                        (error . ,(error-message-string err))
                        (modified . ,(if (buffer-modified-p) t :json-false))))))
    (princ "AH_JSON_BEGIN\n")
    (princ (json-encode
            `((initial . ,initial)
              (afterSave . ,after-save)
              (reopened . ,reopened)
              (beforeStale . ,before-stale)
              (conflict . ,conflict)
              (bufferTextAfterConflict . ,(buffer-substring-no-properties (point-min) (point-max))))))
    (princ "\nAH_JSON_END\n")))
"#,
            uri_json = serde_json::to_string(&uri)?,
            branch_json = serde_json::to_string(&setup.branch_id)?,
            path_json = serde_json::to_string(FILE_PATH)?,
            saved_json = serde_json::to_string(SAVED)?,
            external_json = serde_json::to_string(EXTERNAL)?,
            stale_json = serde_json::to_string(STALE)?,
        ),
    )
    .await?;

    assert_eq!(state["initial"].as_str(), Some(INITIAL), "{state}");
    assert_eq!(state["afterSave"]["modified"], false, "{state}");
    assert_eq!(state["reopened"].as_str(), Some(SAVED), "{state}");
    assert!(
        state["beforeStale"]["expectedHead"].as_str().is_some(),
        "reopened Emacs BranchFS buffer must retain an expected head before stale write: {state}"
    );
    assert_eq!(state["conflict"]["ok"], false, "{state}");
    let error = state["conflict"]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("currentHead") && error.contains("expectedHead"),
        "stale conflict should surface exact head evidence: {state}"
    );
    assert_eq!(state["conflict"]["modified"], true, "{state}");
    assert_eq!(
        state["bufferTextAfterConflict"].as_str(),
        Some(STALE),
        "{state}"
    );
    assert_eq!(
        read_branch_file(&harness, &setup.branch_id, FILE_PATH).await?,
        EXTERNAL.as_bytes(),
        "stale Emacs save must not overwrite newer daemon bytes"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_branchfs_tree_operations() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let setup = setup_branch(&harness, "emacs-tree").await?;
    let root_uri = format!("agent-harbor://branch/{}/", setup.branch_id);
    let dir_uri = format!("agent-harbor://branch/{}/src/generated", setup.branch_id);
    let file_uri = format!("{dir_uri}/note.txt");
    let renamed_uri = format!("agent-harbor://branch/{}/src/renamed.txt", setup.branch_id);
    let copy_uri = format!("agent-harbor://branch/{}/src/copied.txt", setup.branch_id);
    let base_uri = format!("agent-harbor://base/{}/{}", setup.branch_id, FILE_PATH);

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor)
  (agent-harbor-daemon-refresh)
  (let ((root {root_json})
        (dir {dir_json})
        (file {file_json})
        (renamed {renamed_json})
        (copy {copy_json})
        (base {base_json})
        (readonly nil))
    (make-directory dir)
    (write-region {tree_json} nil file nil 'quiet)
    (let ((listing (directory-files root nil nil t))
          (completion (file-name-all-completions "edit" (concat root "src/"))))
      (rename-file file renamed)
      (copy-file renamed copy t)
      (delete-file renamed)
      (delete-file copy)
      (delete-directory dir)
      (condition-case err
          (progn
            (write-region "nope\n" nil base nil 'quiet)
            (setq readonly `((ok . t) (error . nil))))
        (error
         (setq readonly `((ok . :json-false) (error . ,(error-message-string err))))))
      (princ "AH_JSON_BEGIN\n")
      (princ (json-encode
              `((listing . ,(vconcat listing))
                (completion . ,(vconcat completion))
                (renamedExistsAfterDelete . ,(if (file-exists-p renamed) t :json-false))
                (dirExistsAfterDelete . ,(if (file-exists-p dir) t :json-false))
                (readonly . ,readonly))))
      (princ "\nAH_JSON_END\n"))))
"#,
            root_json = serde_json::to_string(&root_uri)?,
            dir_json = serde_json::to_string(&dir_uri)?,
            file_json = serde_json::to_string(&file_uri)?,
            renamed_json = serde_json::to_string(&renamed_uri)?,
            copy_json = serde_json::to_string(&copy_uri)?,
            base_json = serde_json::to_string(&base_uri)?,
            tree_json = serde_json::to_string("tree content from Emacs\n")?,
        ),
    )
    .await?;

    assert!(
        strings(&state["listing"])?.iter().any(|item| item == "src"),
        "directory-files should list src: {state}"
    );
    assert!(
        strings(&state["completion"])?.iter().any(|item| item == "editable.txt"),
        "completion should include existing branch file: {state}"
    );
    assert_eq!(state["renamedExistsAfterDelete"], false, "{state}");
    assert_eq!(state["dirExistsAfterDelete"], false, "{state}");
    assert_eq!(state["readonly"]["ok"], false, "{state}");
    assert!(
        state["readonly"]["error"].as_str().unwrap_or_default().contains("read-only"),
        "base URI writes must be rejected as read-only: {state}"
    );
    assert_eq!(
        read_branch_file(&harness, &setup.branch_id, FILE_PATH).await?,
        INITIAL.as_bytes(),
        "read-only base write attempt must not alter branch head file"
    );

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_neovim_remote_branchfs_read_only_import() -> Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "Remote BranchFS read-only import tests require loaded macFUSE on macOS"
        );
    }
    configure_short_socket_dir()?;
    let mut source = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    let mut receiver = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    source.health_check().await?;
    receiver.health_check().await?;

    let setup = setup_branch(&source, "remote-read-only-import").await?;
    let import_url = format!(
        "agent-harbor://fs/branch/{}?host={}",
        urlencoding::encode(&setup.branch_id),
        urlencoding::encode(source.daemon_base_url())
    );
    let imported = post_json(
        &receiver,
        "/api/v1/agentharborfs/imports",
        &json!({ "url": import_url }),
    )
    .await?;
    let imported_branch = imported["branchId"].as_str().context("import branchId")?;
    let uri = format!("agent-harbor://branch/{imported_branch}/{FILE_PATH}");

    let emacs = run_emacs_json(
        &receiver,
        &format!(
            r#"
(progn
  (require 'agent-harbor)
  (agent-harbor-daemon-refresh)
  (let ((uri {uri_json})
        (write-result nil))
    (find-file uri)
    (let ((initial (buffer-substring-no-properties (point-min) (point-max)))
          (readonly buffer-read-only))
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "emacs remote import write attempt\n"))
      (condition-case err
          (progn
            (write-region (point-min) (point-max) uri nil 'quiet)
            (setq write-result `((ok . t) (error . nil))))
        (error
         (setq write-result `((ok . :json-false)
                              (error . ,(error-message-string err))
                              (modified . ,(if (buffer-modified-p) t :json-false))))))
      (princ "AH_JSON_BEGIN\n")
      (princ (json-encode
              `((initial . ,initial)
                (readonly . ,(if readonly t :json-false))
                (write . ,write-result))))
      (princ "\nAH_JSON_END\n"))))
"#,
            uri_json = serde_json::to_string(&uri)?,
        ),
    )
    .await?;

    let neovim = run_neovim_json(
        &receiver,
        &format!(
            r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{ poll_interval_ms = 100, probe_timeout_ms = 5000, auto_start = false }},
}})
local branchfs = require("agent-harbor.branchfs")
local uri = {uri_json}
vim.cmd("edit " .. vim.fn.fnameescape(uri))
local initial = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, true), "\n") .. "\n"
local readonly = vim.bo.readonly
vim.bo.modifiable = true
vim.bo.readonly = false
vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ "neovim remote import write attempt" }})
local ok, err = pcall(function()
  branchfs.write(uri, 0)
end)
print("AH_JSON_BEGIN")
print(vim.json.encode({{
  initial = initial,
  readonly = readonly,
  write = {{
    ok = ok,
    error = tostring(err),
    modified = vim.bo.modified,
  }},
}}))
print("AH_JSON_END")
os.exit(0)
"#,
            uri_json = serde_json::to_string(&uri)?,
        ),
        "emacs-neovim-remote-branchfs-read-only.lua",
    )
    .await?;

    assert_eq!(emacs["initial"].as_str(), Some(INITIAL), "{emacs}");
    assert_eq!(emacs["readonly"], true, "{emacs}");
    assert_eq!(emacs["write"]["ok"], false, "{emacs}");
    assert!(
        emacs["write"]["error"].as_str().unwrap_or_default().contains("read-only"),
        "Emacs read-only import write should surface permission evidence: {emacs}"
    );
    assert_eq!(emacs["write"]["modified"], true, "{emacs}");

    assert_eq!(neovim["initial"].as_str(), Some(INITIAL), "{neovim}");
    assert_eq!(neovim["readonly"], true, "{neovim}");
    assert_eq!(neovim["write"]["ok"], false, "{neovim}");
    assert!(
        neovim["write"]["error"].as_str().unwrap_or_default().contains("read-only"),
        "Neovim read-only import write should surface permission evidence: {neovim}"
    );
    assert_eq!(neovim["write"]["modified"], true, "{neovim}");
    assert_eq!(
        read_branch_file(&source, &setup.branch_id, FILE_PATH).await?,
        INITIAL.as_bytes(),
        "read-only imported BranchFS write attempts must not mutate the source branch"
    );

    receiver.shutdown().await?;
    source.shutdown().await?;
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
    let branch = create_branch(harness, &base, &task.session_id, name).await?;
    Ok(BranchSetup { branch_id: branch })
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
            "acpStdioLaunchCommand": { "binary": "true", "args": [] }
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
        .await
        .with_context(|| format!("POST {path}"))?;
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

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir)?;

    let output = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("running Emacs BranchFS harness")?;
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

async fn run_neovim_json(
    harness: &ScenarioHarness,
    script: &str,
    script_name: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let nvim_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let script_path = tmp_dir.join(script_name);
    std::fs::write(&script_path, script)?;

    let output = Command::new("nvim")
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-n")
        .arg("--cmd")
        .arg(format!("set rtp^={}", nvim_dir.display()))
        .arg("-l")
        .arg(&script_path)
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
    if !output.status.success() {
        bail!(
            "Neovim exited with status {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            stdout,
            stderr
        );
    }
    let combined = format!("{stdout}\n{stderr}");
    extract_marked_json(&combined).with_context(|| {
        format!("extracting marked JSON from Neovim stdout\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let marker_start = stdout.find(JSON_BEGIN.trim()).context("missing AH_JSON_BEGIN marker")?;
    let start = stdout[marker_start..]
        .find('\n')
        .map(|offset| marker_start + offset + 1)
        .context("missing newline after AH_JSON_BEGIN marker")?;
    let end = stdout[start..].find(JSON_END.trim()).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(stdout[start..end].trim()).context("parsing Emacs JSON payload")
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
    let path = repo_root()?.join(".tmp").join("m51-emacs").join(format!(
        "{}-{}-{}",
        name,
        std::process::id(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path)?;
    Ok(path)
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

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}
