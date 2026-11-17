// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "AH_JSON_END";
pub const SHARED_PATH: &str = "src/lib.rs";
pub const BRANCH_A_ONLY: &str = "src/a_only.rs";
pub const BRANCH_B_ONLY: &str = "src/b_only.rs";
pub const BASE_CONTENT: &str = "pub fn flavor() -> &'static str {\n    \"base\"\n}\n";
pub const HEAD_A_CONTENT: &str = "pub fn flavor() -> &'static str {\n    \"branch-a\"\n}\n";
pub const HEAD_B_CONTENT: &str = "pub fn flavor() -> &'static str {\n    \"branch-b\"\n}\n\npub fn branch_hash() -> &'static str {\n    \"m20-b\"\n}\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
#[allow(dead_code)]
pub struct BranchFixture {
    pub task_id: String,
    pub session_id: String,
    pub branch_id: String,
    pub root: PathBuf,
    pub daemon_files: Value,
    pub shared_sha256: String,
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct GitBridgeFixture {
    pub branch_a: BranchFixture,
    pub branch_b: BranchFixture,
}

pub async fn setup_git_bridge_fixture(
    harness: &ScenarioHarness,
    name: &str,
) -> Result<GitBridgeFixture> {
    let root = prepare_workspace_root(name)?;
    let branch_a = setup_branch(
        harness,
        &root.join("m20-branch-a"),
        name,
        "branch-a",
        HEAD_A_CONTENT,
        BRANCH_A_ONLY,
        "pub const A_ONLY: &str = \"m20-a\";\n",
    )
    .await?;
    let branch_b = setup_branch(
        harness,
        &root.join("m20-branch-b"),
        name,
        "branch-b",
        HEAD_B_CONTENT,
        BRANCH_B_ONLY,
        "pub const B_ONLY: &str = \"m20-b\";\n",
    )
    .await?;
    Ok(GitBridgeFixture { branch_a, branch_b })
}

async fn setup_branch(
    harness: &ScenarioHarness,
    root: &Path,
    name: &str,
    branch_name: &str,
    head_content: &str,
    only_path: &str,
    only_content: &str,
) -> Result<BranchFixture> {
    seed_workspace(root)?;
    let (task_id, session_id) = post_task(harness, root, name, branch_name).await?;
    let base_snapshot = create_snapshot(harness, root, &session_id, None, "m20-base").await?;
    let branch_id = create_branch(harness, &base_snapshot, &session_id, branch_name).await?;
    std::fs::write(root.join(SHARED_PATH), head_content)?;
    std::fs::write(root.join(only_path), only_content)?;
    create_snapshot(harness, root, &session_id, Some(&branch_id), "m20-head").await?;
    seed_git_history(root, head_content, only_path, only_content)?;
    let daemon_files = wait_for_session_file(harness, &session_id, SHARED_PATH).await?;
    wait_for_session_file(harness, &session_id, only_path).await?;
    Ok(BranchFixture {
        task_id,
        session_id,
        branch_id,
        root: root.to_path_buf(),
        daemon_files,
        shared_sha256: sha256_hex(head_content.as_bytes()),
    })
}

fn seed_workspace(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root.join("src"))
        .with_context(|| format!("creating {}", root.display()))?;
    std::fs::write(root.join(SHARED_PATH), BASE_CONTENT)?;
    Ok(())
}

fn seed_git_history(
    root: &Path,
    head_content: &str,
    only_path: &str,
    only_content: &str,
) -> Result<()> {
    std::fs::write(root.join(SHARED_PATH), BASE_CONTENT)?;
    let only = root.join(only_path);
    if only.exists() {
        std::fs::remove_file(&only)?;
    }
    run_git(root, &["init"])?;
    run_git(root, &["config", "user.email", "m20@example.invalid"])?;
    run_git(root, &["config", "user.name", "Agent Harbor M20"])?;
    run_git(root, &["add", SHARED_PATH])?;
    run_git(root, &["commit", "-m", "base"])?;
    std::fs::write(root.join(SHARED_PATH), head_content)?;
    std::fs::write(root.join(only_path), only_content)?;
    Ok(())
}

fn run_git(root: &Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .reliable_output()
        .with_context(|| format!("running git {args:?} in {}", root.display()))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}\nstdout:\n{}\nstderr:\n{}",
            root.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

async fn post_task(
    harness: &ScenarioHarness,
    workspace: &Path,
    name: &str,
    branch_name: &str,
) -> Result<(String, String)> {
    let body = json!({
        "prompt": format!("Editor M20 Neovim git bridge setup: {name} {branch_name}"),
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
            "agentHarborTaskTitle": format!("M20 {branch_name}"),
            "agentHarbor.taskTitle": format!("M20 {branch_name}")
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
        .context("task response did not include session_ids[0]")?
        .to_owned();
    Ok((task_id, session_id))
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
) -> Result<String> {
    let body = json!({
        "fromSnapshot": snapshot_id,
        "sessionId": session_id,
        "name": name,
    });
    let value = post_json(harness, "/api/v1/branches", &body).await?;
    value["id"]
        .as_str()
        .map(ToOwned::to_owned)
        .context("branch response did not include id")
}

async fn wait_for_session_file(
    harness: &ScenarioHarness,
    session_id: &str,
    path: &str,
) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let files = session_files(harness, session_id).await?;
        if files["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|file| file["path"].as_str() == Some(path))
        {
            return Ok(files);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for session file {path}: {files}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn session_files(harness: &ScenarioHarness, session_id: &str) -> Result<Value> {
    get_json(
        harness,
        &format!("/api/v1/sessions/{session_id}/files?perPage=100"),
    )
    .await
}

pub async fn get_json(harness: &ScenarioHarness, path: &str) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .get(format!("{}{}", harness.daemon_base_url(), path))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    parse_response(response).await
}

pub async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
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

pub async fn run_neovim_json(
    harness: &ScenarioHarness,
    lua_source: &str,
    script_name: &str,
    plugin_paths: &[PathBuf],
) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let script = harness.evidence_dir().join(script_name);
    let log = harness.evidence_dir().join(script_name.replace(".lua", ".log"));
    let stdout_log = harness.evidence_dir().join(script_name.replace(".lua", ".stdout"));
    let stderr_log = harness.evidence_dir().join(script_name.replace(".lua", ".stderr"));
    let mut prefix = format!(
        "vim.opt.runtimepath:prepend({:?})\n",
        plugin_dir.to_string_lossy()
    );
    for path in plugin_paths.iter().rev() {
        prefix.push_str(&format!(
            "vim.opt.runtimepath:prepend({:?})\n",
            path.to_string_lossy()
        ));
    }
    std::fs::write(&script, format!("{prefix}{lua_source}"))
        .with_context(|| format!("writing Neovim script {}", script.display()))?;

    let mut child = Command::new("nvim")
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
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
                &stdout_log,
                &stderr_log,
            )?;
            bail!(
                "Neovim timed out after {timeout:?}; log: {} ({} bytes){}{}",
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0),
                ide_e2e_harness::editor_output_excerpt("Neovim stderr", &stderr),
                ide_e2e_harness::editor_output_excerpt("Neovim stdout", &stdout)
            );
        }
    };

    let stdout = std::fs::read_to_string(&stdout_log).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
    write_neovim_log(
        &log,
        &script,
        &status.to_string(),
        &stdout,
        &stderr,
        &stdout_log,
        &stderr_log,
    )?;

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
    stdout_log: &Path,
    stderr_log: &Path,
) -> Result<()> {
    std::fs::write(
        log,
        format!(
            "status: {status}\nscript: {}\nstdout_log: {}\nstderr_log: {}\nstdout:\n{}\nstderr:\n{}",
            script.display(),
            stdout_log.display(),
            stderr_log.display(),
            stdout,
            stderr
        ),
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))?;
    Ok(())
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

pub fn configure_short_socket_dir() -> Result<()> {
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

pub fn scenario_path(name: &str) -> PathBuf {
    repo_root()
        .expect("repo root")
        .join("tests")
        .join("ide-e2e")
        .join("scenarios")
        .join(name)
}

pub fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}

#[allow(dead_code)]
pub fn nix_vim_plugin_paths(attrs: &[&str]) -> Result<Vec<PathBuf>> {
    let repo = repo_root()?;
    let mut out = Vec::new();
    for attr in attrs {
        let expr = format!("let pkgs = import <nixpkgs> {{}}; in pkgs.vimPlugins.{attr}");
        let output = std::process::Command::new("nix")
            .args([
                "build",
                "--no-link",
                "--print-out-paths",
                "--impure",
                "--expr",
                &expr,
            ])
            .current_dir(&repo)
            .reliable_output()
            .with_context(|| format!("building Neovim plugin {attr} through Nix"))?;
        if !output.status.success() {
            bail!(
                "failed to build Neovim plugin {attr}\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let path = String::from_utf8(output.stdout)
            .context("Nix output should be UTF-8")?
            .lines()
            .last()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .with_context(|| format!("Nix did not print a store path for {attr}"))?;
        out.push(path);
    }
    Ok(out)
}

pub fn assert_daemon_files_include(files: &Value, path: &str) -> Result<()> {
    assert!(
        files["items"]
            .as_array()
            .context("daemon files items should be an array")?
            .iter()
            .any(|file| file["path"].as_str() == Some(path)),
        "daemon files should include {path}: {files}"
    );
    assert!(
        files["baseSnapshot"]["contentId"].as_str().is_some(),
        "daemon files should include base content hash: {files}"
    );
    assert!(
        files["snapshot"]["contentId"].as_str().is_some(),
        "daemon files should include head content hash: {files}"
    );
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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
    let root = PathBuf::from(runtime_dir).join("ah3").join("m20").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root).with_context(|| format!("removing {}", root.display()))?;
    }
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    Ok(root)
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
