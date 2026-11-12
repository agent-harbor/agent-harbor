// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Stdio as StdStdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const EXPECTED_FILE: &str = "src/lib.rs";
const BASE_CONTENT: &str = "pub fn greeting() -> &'static str {\n    \"hello\"\n}\n";
const HEAD_CONTENT: &str =
    "pub fn greeting() -> &'static str {\n    \"hello from agent harbor\"\n}\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_emacs_magit_section() -> Result<()> {
    configure_short_socket_dir()?;
    ensure_current_ah_binary()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_magit_fixture(&harness, "section").await?;
    let daemon = session_files(&harness, &setup.session_id).await?;
    assert_daemon_file_metadata(&daemon, &setup)?;

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-magit-section {root_json} {session_json} {file_json} 10.0)))
"#,
            root_json = serde_json::to_string(&setup.root)?,
            session_json = serde_json::to_string(&setup.session_id)?,
            file_json = serde_json::to_string(EXPECTED_FILE)?,
        ),
    )
    .await?;

    assert!(
        state["magitVersion"].as_str().is_some_and(|version| !version.is_empty()),
        "test must load real Magit: {state}"
    );
    let text = state["bufferText"].as_str().unwrap_or_default();
    let agent_pos =
        text.find("Agent Harbor").context("Magit buffer missing Agent Harbor section")?;
    let unstaged_pos = text
        .find("Unstaged changes")
        .context("Magit buffer missing Unstaged changes section")?;
    assert!(
        agent_pos < unstaged_pos,
        "Agent Harbor section should be above Unstaged changes:\n{text}"
    );
    assert_eq!(
        state["pointFile"].as_str(),
        Some(EXPECTED_FILE),
        "Agent Harbor row should carry daemon file metadata: {state}"
    );
    assert_state_matches_daemon(&state["state"], &daemon, &setup)?;

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_checkpoint() -> Result<()> {
    configure_short_socket_dir()?;
    ensure_current_ah_binary()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_magit_fixture(&harness, "checkpoint").await?;
    let message = "M19 checkpoint from Emacs Magit";
    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (agent-harbor-e2e-magit-checkpoint
    {root_json} {session_json} {file_json} {message_json} 10.0)))
"#,
            root_json = serde_json::to_string(&setup.root)?,
            session_json = serde_json::to_string(&setup.session_id)?,
            file_json = serde_json::to_string(EXPECTED_FILE)?,
            message_json = serde_json::to_string(message)?,
        ),
    )
    .await?;

    assert_eq!(
        state["commitBufferOpened"], true,
        "c on an Agent Harbor Magit row should open a checkpoint buffer: {state}"
    );
    assert_eq!(
        state["response"]["message"].as_str(),
        Some(message),
        "checkpoint response should echo the submitted message: {state}"
    );
    assert_eq!(
        state["response"]["branchId"].as_str(),
        Some(setup.branch_id.as_str()),
        "checkpoint response should record the AgentHarborFS branch id: {state}"
    );
    assert_eq!(
        state["after"]["state"]["snapshot"]["id"].as_str(),
        state["response"]["snapshot"]["id"].as_str(),
        "Magit refresh should use the checkpoint head snapshot after C-c C-c: {state}"
    );

    let session = get_json(&harness, &format!("/api/v1/sessions/{}", setup.session_id)).await?;
    assert_eq!(
        session["agentharborfsBranchId"].as_str(),
        Some(setup.branch_id.as_str()),
        "daemon session metadata should record checkpoint branch id: {session}"
    );
    assert_eq!(
        session["headSnapshot"]["id"].as_str(),
        state["response"]["snapshot"]["id"].as_str(),
        "daemon session head snapshot should advance to checkpoint: session={session}, state={state}"
    );

    let timeline = get_json(
        &harness,
        &format!("/api/v1/sessions/{}/timeline", setup.session_id),
    )
    .await?;
    assert!(
        timeline["moments"].as_array().into_iter().flatten().any(|moment| {
            moment["kind"].as_str() == Some("checkpoint")
                && moment["label"].as_str() == Some(message)
                && moment["fsSnapshotId"].as_str() == state["response"]["snapshot"]["id"].as_str()
        }),
        "daemon timeline should record checkpoint message and snapshot: {timeline}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct MagitFixture {
    root: PathBuf,
    task_id: String,
    session_id: String,
    branch_id: String,
}

async fn setup_magit_fixture(harness: &ScenarioHarness, name: &str) -> Result<MagitFixture> {
    let root = prepare_workspace_root(name)?;
    seed_workspace(&root, BASE_CONTENT)?;
    let (task_id, session_id) = post_task(harness, &root, name).await?;
    let base = create_snapshot(harness, &root, &session_id, None, "m19-base").await?;
    let branch = create_branch(harness, &base, &session_id, "m19-agent-branch").await?;
    std::fs::write(root.join(EXPECTED_FILE), HEAD_CONTENT)?;
    create_snapshot(harness, &root, &session_id, Some(&branch), "m19-head").await?;
    seed_git_history(&root)?;
    wait_for_session_file(harness, &session_id, EXPECTED_FILE).await?;
    Ok(MagitFixture {
        root,
        task_id,
        session_id,
        branch_id: branch,
    })
}

fn seed_workspace(root: &Path, content: &str) -> Result<()> {
    std::fs::create_dir_all(root.join("src"))?;
    std::fs::write(root.join(EXPECTED_FILE), content)?;
    Ok(())
}

fn seed_git_history(root: &Path) -> Result<()> {
    std::fs::write(root.join(EXPECTED_FILE), BASE_CONTENT)?;
    run_git(root, &["init"])?;
    run_git(root, &["config", "user.email", "m19@example.invalid"])?;
    run_git(root, &["config", "user.name", "Agent Harbor M19"])?;
    run_git(root, &["add", EXPECTED_FILE])?;
    run_git(root, &["commit", "-m", "base"])?;
    std::fs::write(root.join(EXPECTED_FILE), HEAD_CONTENT)?;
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

fn ensure_current_ah_binary() -> Result<()> {
    let repo = repo_root()?;

    if let Some(path) = std::env::var_os("AH_BIN").map(PathBuf::from) {
        ensure_executable(&path, "AH_BIN")?;
        return Ok(());
    }

    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_ah").map(PathBuf::from) {
        ensure_executable(&path, "CARGO_BIN_EXE_ah")?;
        std::env::set_var("AH_BIN", &path);
        return Ok(());
    }

    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                repo.join(path)
            }
        })
        .unwrap_or_else(|| repo.join("target"));
    let ah_bin = target_dir.join("debug").join(format!("ah{}", std::env::consts::EXE_SUFFIX));
    ensure_executable(&ah_bin, "target/debug/ah")?;
    std::env::set_var("AH_BIN", ah_bin);
    Ok(())
}

fn ensure_executable(path: &Path, source: &str) -> Result<()> {
    let metadata = std::fs::metadata(path).with_context(|| {
        format!(
            "{source} must point to the prebuilt ah binary; missing {}. \
             Run `just test-rust` or `just build-rust-test-binaries` before this test.",
            path.display()
        )
    })?;
    ensure!(
        metadata.is_file(),
        "{source} must point to a file, got {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "{source} is not executable: {}",
            path.display()
        );
    }
    Ok(())
}

async fn post_task(
    harness: &ScenarioHarness,
    workspace: &Path,
    name: &str,
) -> Result<(String, String)> {
    let body = json!({
        "prompt": format!("Editor M19 Magit setup: {name}"),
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
            "agentHarborTaskTitle": format!("M19 Magit {name}"),
            "agentHarbor.taskTitle": format!("M19 Magit {name}")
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
        .context("snapshot response missing id")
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
        .context("branch response missing id")
}

async fn wait_for_session_file(
    harness: &ScenarioHarness,
    session_id: &str,
    path: &str,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let files = session_files(harness, session_id).await?;
        if files["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|file| file["path"].as_str() == Some(path))
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for session file {path}: {files}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn session_files(harness: &ScenarioHarness, session_id: &str) -> Result<Value> {
    get_json(
        harness,
        &format!("/api/v1/sessions/{session_id}/files?perPage=100"),
    )
    .await
}

async fn get_json(harness: &ScenarioHarness, path: &str) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .get(format!("{}{}", harness.daemon_base_url(), path))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    parse_response(response).await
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

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;
    let (emacs, magit_load_paths) = resolve_emacs_with_magit(&repo)?;

    let mut command = Command::new(&emacs);
    command.arg("--quick").arg("--batch");
    for load_path in magit_load_paths {
        command.arg("-L").arg(load_path);
    }
    command
        .arg("-L")
        .arg(&emacs_dir)
        .arg("-L")
        .arg(&emacs_tests_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(StdStdio::piped())
        .stderr(StdStdio::piped());

    let output = command
        .output()
        .await
        .with_context(|| format!("running Emacs batch harness via {}", emacs.display()))?;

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

fn resolve_emacs_with_magit(repo: &Path) -> Result<(PathBuf, Vec<PathBuf>)> {
    let emacs = PathBuf::from("emacs");
    if command_emacs_supports_magit(&emacs, &[]) {
        return Ok((emacs, Vec::new()));
    }

    // Derive the load-path from magit's own `propagatedBuildInputs` rather
    // than hand-rolling the list. The hand-rolled variant breaks every time
    // upstream magit reshuffles its dependency closure (cond-let was added,
    // then removed; llama and compat have similarly drifted in and out),
    // and the developer's local `<nixpkgs>` snapshot is unlikely to match
    // the snapshot whoever last touched this test was using. The dynamic
    // form auto-tracks whatever the installed nixpkgs says magit needs.
    let output = std::process::Command::new("nix")
        .args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            "--expr",
            "let pkgs = import <nixpkgs> {}; m = pkgs.emacsPackages.magit; in \
             pkgs.symlinkJoin { name = \"emacs-magit-load-paths\"; \
             paths = [ m ] ++ m.propagatedBuildInputs; }",
        ])
        .current_dir(repo)
        .reliable_output()
        .context("building Magit load-path fixture through Nix")?;
    if !output.status.success() {
        bail!(
            "failed to build Magit load-path fixture\nstdout:\n{}\nstderr:\n{}",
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
        .context("Nix did not print a Magit load-path fixture output path")?;
    let elpa = path.join("share").join("emacs").join("site-lisp").join("elpa");
    let mut load_paths = Vec::new();
    for entry in std::fs::read_dir(&elpa).with_context(|| format!("reading {}", elpa.display()))? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            load_paths.push(entry.path());
        }
    }
    load_paths.sort();
    if !command_emacs_supports_magit(&emacs, &load_paths) {
        bail!("plain Emacs did not load Magit from {}", elpa.display());
    }
    Ok((emacs, load_paths))
}

fn command_emacs_supports_magit(command: &Path, load_paths: &[PathBuf]) -> bool {
    let mut cmd = std::process::Command::new(command);
    cmd.arg("--quick").arg("--batch");
    for load_path in load_paths {
        cmd.arg("-L").arg(load_path);
    }
    cmd.arg("--eval")
        .arg("(kill-emacs (if (require 'magit nil t) 0 1))")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.status().is_ok_and(|status| status.success())
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let start = stdout.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = stdout[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&stdout[start..end]).context("parsing Emacs JSON payload")
}

fn assert_daemon_file_metadata(daemon: &Value, setup: &MagitFixture) -> Result<()> {
    assert!(
        daemon["items"]
            .as_array()
            .context("daemon files items should be an array")?
            .iter()
            .any(|file| file["path"].as_str() == Some(EXPECTED_FILE)
                && file["status"].as_str() == Some("modified")),
        "daemon modified-file metadata should include {EXPECTED_FILE}: {daemon}, setup={setup:?}"
    );
    assert!(
        daemon["baseSnapshot"]["id"].as_str().is_some(),
        "daemon response should include base snapshot: {daemon}"
    );
    assert!(
        daemon["snapshot"]["id"].as_str().is_some(),
        "daemon response should include head snapshot: {daemon}"
    );
    Ok(())
}

fn assert_state_matches_daemon(state: &Value, daemon: &Value, setup: &MagitFixture) -> Result<()> {
    assert_eq!(
        state["sessionId"].as_str(),
        Some(setup.session_id.as_str()),
        "SCM state should carry daemon session id: {state}"
    );
    assert_eq!(
        state["taskId"].as_str(),
        Some(setup.task_id.as_str()),
        "SCM state should map session back to daemon task id: {state}"
    );
    assert_eq!(
        state["branchId"].as_str(),
        Some(setup.branch_id.as_str()),
        "SCM state should carry daemon branch id: {state}"
    );
    assert_eq!(
        state["baseSnapshot"]["id"].as_str(),
        daemon["baseSnapshot"]["id"].as_str(),
        "base snapshot id should match daemon files metadata: state={state}, daemon={daemon}"
    );
    assert_eq!(
        state["baseSnapshot"]["contentId"].as_str(),
        daemon["baseSnapshot"]["contentId"].as_str(),
        "base content hash should match daemon files metadata: state={state}, daemon={daemon}"
    );
    assert_eq!(
        state["snapshot"]["id"].as_str(),
        daemon["snapshot"]["id"].as_str(),
        "head snapshot id should match daemon files metadata: state={state}, daemon={daemon}"
    );
    assert_eq!(
        state["snapshot"]["contentId"].as_str(),
        daemon["snapshot"]["contentId"].as_str(),
        "head content hash should match daemon files metadata: state={state}, daemon={daemon}"
    );
    assert!(
        state["files"]
            .as_array()
            .context("SCM state files should be an array")?
            .iter()
            .any(|file| file["path"].as_str() == Some(EXPECTED_FILE)
                && file["status"].as_str() == Some("modified")),
        "SCM state should include daemon modified-file metadata: {state}"
    );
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
    let root = PathBuf::from(runtime_dir).join("ah3").join("m19").join(suffix);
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
