// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const NEOVIM_HARNESS_TIMEOUT: Duration = Duration::from_secs(60);
const DIRTY_REMOTE_TEXT: &str = "remote branch import ok\nsource=full-ahr\nworking-tree=dirty\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_neovim_remote_branch_import() -> Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "Neovim remote AgentHarborFS import tests require loaded macFUSE on macOS"
        );
    }
    configure_short_socket_dir()?;
    let mut source = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    let mut receiver = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    source.health_check().await?;
    receiver.health_check().await?;

    let remote = create_remote_branch(source.daemon_base_url(), "neovim").await?;
    let import_url = format!(
        "agent-harbor://fs/branch/{}?host={}",
        url_escape(&remote.branch_id),
        url_escape(source.daemon_base_url())
    );
    let state = run_neovim_json(
        &receiver,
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

local uri = {url_json}
vim.cmd("AgentHarborGoto " .. uri)
local result = require("agent-harbor.uri").last_result
local mount_path = result.mountPath
local file = io.open(mount_path .. "/imports/remote.txt", "rb")
if not file then
  error("failed to open imported remote.txt")
end
local read_text = file:read("*a")
file:close()
local status = require("agent-harbor.rest").branch_status(require("agent-harbor.daemon").endpoint, result.branchId)
print("AH_JSON_BEGIN")
print(vim.json.encode({{ result = result, readText = read_text, status = status, cwd = vim.fn.getcwd() }}))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
os.exit(0)
"#,
            url_json = serde_json::to_string(&import_url)?,
        ),
        "neovim-remote-import.lua",
    )
    .await?;

    let mount_path = state["result"]["mountPath"]
        .as_str()
        .context("Neovim result should include mountPath")?;
    assert_eq!(
        state["result"]["branchId"].as_str(),
        Some(remote.branch_id.as_str())
    );
    assert_eq!(state["readText"].as_str(), Some(DIRTY_REMOTE_TEXT));
    assert_eq!(
        state["cwd"].as_str(),
        Some(mount_path),
        ":AgentHarborGoto should tcd to the imported mount path: {state}"
    );
    assert!(Path::new(mount_path).join(".git/HEAD").is_file());

    source.shutdown().await?;
    let offline_read = run_neovim_json(
        &receiver,
        &format!(
            r#"
local mount_path = {mount_path_json}
local remote = io.open(mount_path .. "/imports/remote.txt", "rb")
if not remote then
  error("failed to open imported remote.txt after source shutdown")
end
local remote_text = remote:read("*a")
remote:close()
local offline = io.open(mount_path .. "/imports/offline.txt", "rb")
if not offline then
  error("failed to open imported offline.txt after source shutdown")
end
local offline_text = offline:read("*a")
offline:close()
print("AH_JSON_BEGIN")
print(vim.json.encode({{ remoteText = remote_text, offlineText = offline_text }}))
print("AH_JSON_END")
os.exit(0)
"#,
            mount_path_json = serde_json::to_string(mount_path)?,
        ),
        "neovim-remote-import-offline.lua",
    )
    .await?;
    assert_eq!(offline_read["remoteText"].as_str(), Some(DIRTY_REMOTE_TEXT));
    assert_eq!(
        offline_read["offlineText"].as_str(),
        Some("offline full-ahr carried file\n")
    );

    let git_home = prepare_git_home("neovim")?;
    let log_output = run_git_capture(
        Path::new(mount_path),
        &["log", "--oneline", "--", "imports/remote.txt"],
        &git_home,
    )?;
    assert!(
        log_output.contains("base import history"),
        "native git log should inspect imported history, got {log_output:?}"
    );
    let status_output = run_git_capture(
        Path::new(mount_path),
        &["status", "--porcelain=v1", "--untracked-files=all"],
        &git_home,
    )?;
    assert!(
        status_output.lines().any(|line| line == " M imports/remote.txt"),
        "native git status should report dirty tracked file, got {status_output:?}"
    );
    assert!(
        status_output.lines().any(|line| line == "?? notes.md"),
        "native git status should report untracked file, got {status_output:?}"
    );

    let receiver_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building receiver REST client")?;
    let status = get_json(
        &receiver_client,
        receiver.daemon_base_url(),
        &format!(
            "/api/v1/agentharborfs/branches/{}/status",
            url_escape(&remote.branch_id)
        ),
    )
    .await?;
    assert_eq!(
        status["materialization"]["state"].as_str(),
        Some("complete"),
        "full-AHR import should be materialized: {status}"
    );
    assert_eq!(
        status["fetch"]["state"].as_str(),
        Some("complete"),
        "all full-AHR blobs should be local: {status}"
    );
    assert_eq!(
        status["fetch"]["blobsFetched"].as_u64(),
        status["fetch"]["blobsTotal"].as_u64(),
        "full-AHR fetch status should be complete: {status}"
    );
    assert_eq!(
        status["import"]["sourceBlobRequests"].as_u64(),
        Some(0),
        "full-AHR editor import must not lazy-fetch source blobs: {status}"
    );
    assert!(
        status["import"]["localBlobHits"].as_u64().unwrap_or_default() > 0,
        "offline reads should be receiver-local blob hits: {status}"
    );
    assert!(
        status["import"]["snapshotIndexEntries"].as_u64().unwrap_or_default() > 0,
        "full-AHR import should expose snapshot index evidence: {status}"
    );
    assert_eq!(
        status["import"]["snapshotIndexBlobReads"].as_u64(),
        status["import"]["snapshotIndexEntries"].as_u64(),
        "snapshot index reads should match entries: {status}"
    );
    assert!(
        status["import"]["errors"].is_null()
            || status["import"]["errors"].as_array().is_some_and(Vec::is_empty),
        "full-AHR editor import should not record lazy fetch errors: {status}"
    );

    receiver.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct RemoteBranch {
    branch_id: String,
}

async fn create_remote_branch(base_url: &str, name: &str) -> Result<RemoteBranch> {
    let workspace = prepare_source_workspace(name)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building REST client")?;
    let snapshot: Value = post_json(
        &client,
        base_url,
        "/api/v1/snapshots",
        json!({"workspacePath": workspace, "name": format!("m55-{name}-source")}),
    )
    .await?;
    let branch: Value = post_json(
        &client,
        base_url,
        "/api/v1/branches",
        json!({"fromSnapshot": snapshot["id"], "name": format!("m55-{name}-remote")}),
    )
    .await?;
    let branch_id = branch["id"].as_str().context("branch response should include id")?.to_string();
    let manifest = get_json(
        &client,
        base_url,
        &format!(
            "/api/v1/agentharborfs/branches/{}/manifest",
            url_escape(&branch_id)
        ),
    )
    .await?;
    assert!(
        manifest["entries"]
            .as_array()
            .context("manifest entries should be an array")?
            .iter()
            .any(|entry| entry["path"].as_str() == Some(".git/HEAD")),
        "manifest should include .git metadata: {manifest}"
    );
    Ok(RemoteBranch { branch_id })
}

async fn post_json(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
    body: Value,
) -> Result<Value> {
    let response = client
        .post(format!("{base_url}{path}"))
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    decode_json_response(response).await
}

async fn get_json(client: &reqwest::Client, base_url: &str, path: &str) -> Result<Value> {
    let response = client
        .get(format!("{base_url}{path}"))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    decode_json_response(response).await
}

async fn decode_json_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await.context("reading response body")?;
    if !status.is_success() {
        bail!("REST request failed with {status}: {text}");
    }
    serde_json::from_str(&text).context("parsing JSON response")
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
                "Neovim timed out after {:?}; killed process; log: {} ({} bytes){}{}",
                NEOVIM_HARNESS_TIMEOUT,
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0),
                ide_e2e_harness::editor_output_excerpt("Neovim stderr", &stderr),
                ide_e2e_harness::editor_output_excerpt("Neovim stdout", &stdout)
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
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn prepare_source_workspace(name: &str) -> Result<String> {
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
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(format!(
        "m55-neovim-{name}-{}-{}",
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    std::fs::create_dir_all(workspace.join("imports"))
        .with_context(|| format!("creating {}", workspace.display()))?;
    std::fs::write(
        workspace.join("imports").join("remote.txt"),
        "committed remote import base\n",
    )?;
    std::fs::write(
        workspace.join("imports").join("offline.txt"),
        "offline full-ahr carried file\n",
    )?;
    if run_git(&workspace, &["init", "-b", "main"]).is_err() {
        run_git(&workspace, &["init"])?;
        run_git(&workspace, &["checkout", "-b", "main"])?;
    }
    run_git(&workspace, &["config", "user.name", "Agent Harbor"])?;
    run_git(
        &workspace,
        &["config", "user.email", "agent-harbor@example.test"],
    )?;
    run_git(
        &workspace,
        &["add", "imports/remote.txt", "imports/offline.txt"],
    )?;
    run_git(&workspace, &["commit", "-m", "base import history"])?;
    std::fs::write(
        workspace.join("imports").join("remote.txt"),
        DIRTY_REMOTE_TEXT,
    )?;
    std::fs::write(workspace.join("notes.md"), "untracked editor context\n")?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn prepare_git_home(name: &str) -> Result<PathBuf> {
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
    let home = PathBuf::from(runtime_dir).join("ah3").join(format!(
        "m55-neovim-git-home-{name}-{}-{}",
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    Ok(home)
}

fn run_git(workspace: &Path, args: &[&str]) -> Result<()> {
    let output = StdCommand::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .reliable_output()
        .with_context(|| format!("running git {args:?} in {}", workspace.display()))?;
    if output.status.success() {
        return Ok(());
    }
    bail!(
        "git {:?} failed in {}: stdout={} stderr={}",
        args,
        workspace.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_git_capture(workspace: &Path, args: &[&str], home: &Path) -> Result<String> {
    let output = StdCommand::new("git")
        .arg("-c")
        .arg(format!("safe.directory={}", workspace.display()))
        .arg("-C")
        .arg(workspace)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("HOME", home)
        .reliable_output()
        .with_context(|| format!("running git {args:?} in {}", workspace.display()))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    bail!(
        "git {:?} failed in {}: stdout={} stderr={}",
        args,
        workspace.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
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

fn url_escape(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}
