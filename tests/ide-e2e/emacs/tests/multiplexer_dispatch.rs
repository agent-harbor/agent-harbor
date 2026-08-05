// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};

const EMACS_READY_TIMEOUT: Duration = Duration::from_secs(90);
const EMACS_MUX_RESULT_TIMEOUT: Duration = Duration::from_secs(30);
const EMACS_CLIENT_MARKER_TIMEOUT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn scenario_emacs_open_new_instance_tmux() -> Result<()> {
    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    let result = scenario_emacs_open_new_instance_tmux_inner(&mut harness).await;
    let shutdown = harness.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

async fn scenario_emacs_open_new_instance_tmux_inner(harness: &mut ScenarioHarness) -> Result<()> {
    harness.health_check().await?;

    let repo = repo_root()?;
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let ah_bin = resolve_workspace_binary(&repo, "ah", "ah-cli", "AH_BIN")?;
    let workspace = prepare_workspace(harness.evidence_dir(), "emacs-m18")?;
    let posted = post_task(harness, "Emacs M18 mux dispatch", &workspace).await?;
    let branch_id = create_branch_for_task(harness, &workspace, &posted.session_id).await?;

    let marker = harness.evidence_dir().join("emacs-client-cwd.txt");
    let client = write_client_fixture(
        &harness.evidence_dir().join("emacsclient-fixture.sh"),
        &marker,
    )?;
    let ready_path = harness.evidence_dir().join("emacs-ready");
    let go_path = harness.evidence_dir().join("emacs-go");
    let error_path = harness.evidence_dir().join("emacs-error.txt");
    let result_path = harness.evidence_dir().join("emacs-mux-result.json");
    let elisp = harness.evidence_dir().join("emacs-mux.el");
    let socket = format!("ah-m18-emacs-{}", std::process::id());
    let session = format!("ah-m18-emacs-{}", std::process::id());
    let tmux_tmp = tmp_dir.join("tmux-emacs");
    std::fs::create_dir_all(&tmux_tmp)?;
    write_emacs_script(EmacsScript {
        path: &elisp,
        ah_bin: &ah_bin,
        client: &client,
        daemon_base_url: harness.daemon_base_url(),
        pid_file: harness.webui_pid_file(),
        tmux_tmp: &tmux_tmp,
        ready_path: &ready_path,
        go_path: &go_path,
        error_path: &error_path,
        result_path: &result_path,
        task_id: &posted.task_id,
    })?;

    tmux(&socket, &tmux_tmp)
        .args(["kill-session", "-t", &session])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();

    let command = format!(
        "env AH_WEBUI_PID_FILE={} AH_DAEMON_URL={} TMPDIR={} TMUX_TMPDIR={} {} --quick --batch -L {} -l {}",
        shell_quote(&harness.webui_pid_file().to_string_lossy()),
        shell_quote(harness.daemon_base_url()),
        shell_quote(&tmp_dir.to_string_lossy()),
        shell_quote(&tmux_tmp.to_string_lossy()),
        shell_quote("emacs"),
        shell_quote(&repo.join("ide-plugins").join("emacs").to_string_lossy()),
        shell_quote(&elisp.to_string_lossy())
    );
    let status = tmux(&socket, &tmux_tmp)
        .args([
            "new-session",
            "-d",
            "-s",
            &session,
            "-n",
            "idle",
            "sleep 120",
        ])
        .status()
        .context("starting tmux fixture")?;
    if !status.success() {
        bail!("tmux new-session failed with {status}");
    }
    let tmux_guard = TmuxSessionGuard::new(socket.clone(), tmux_tmp.clone(), session.clone());
    let status = tmux(&socket, &tmux_tmp)
        .args(["new-window", "-t", &session, "-n", "emacs", &command])
        .status()
        .context("starting Emacs inside tmux")?;
    if !status.success() {
        bail!("tmux new-window failed with {status}");
    }
    wait_for_file_or_error(&ready_path, &error_path, EMACS_READY_TIMEOUT)
        .context("waiting for Emacs ready gate")?;
    let before = list_tmux_windows(&socket, &tmux_tmp, &session)?;
    std::fs::write(&go_path, b"go")?;

    wait_for_file_or_error(&result_path, &error_path, EMACS_MUX_RESULT_TIMEOUT)
        .context("waiting for Emacs mux result")?;
    wait_for_file(&marker, EMACS_CLIENT_MARKER_TIMEOUT).context("waiting for client cwd marker")?;
    let after = list_tmux_windows(&socket, &tmux_tmp, &session)?;
    let result: Value = serde_json::from_str(&std::fs::read_to_string(&result_path)?)?;
    let rooted = std::fs::read_to_string(&marker)?.trim().to_string();

    let created_title = format!("AH {}", posted.task_id);
    assert!(
        !before.iter().any(|window| window.contains(&created_title))
            && after.iter().any(|window| window.contains(&created_title)),
        "tmux should create a new Agent Harbor window: before={before:?} after={after:?}"
    );
    assert_eq!(result["host"], "tmux", "Emacs should detect tmux: {result}");
    assert_eq!(
        result["taskId"].as_str(),
        Some(posted.task_id.as_str()),
        "result should use selected daemon task: {result}"
    );
    assert_eq!(
        result["branchId"].as_str(),
        Some(branch_id.as_str()),
        "result should use daemon branch metadata: {result}"
    );
    assert_eq!(
        Path::new(&rooted),
        workspace.as_path(),
        "client fixture should be rooted at selected branch workspace"
    );

    drop(tmux_guard);
    Ok(())
}

struct TmuxSessionGuard {
    socket: String,
    tmux_tmp: PathBuf,
    session: String,
}

impl TmuxSessionGuard {
    fn new(socket: String, tmux_tmp: PathBuf, session: String) -> Self {
        Self {
            socket,
            tmux_tmp,
            session,
        }
    }
}

impl Drop for TmuxSessionGuard {
    fn drop(&mut self) {
        let _ = tmux(&self.socket, &self.tmux_tmp)
            .args(["kill-session", "-t", &self.session])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

struct PostedTask {
    task_id: String,
    session_id: String,
}

async fn post_task(harness: &ScenarioHarness, title: &str, workspace: &Path) -> Result<PostedTask> {
    let value = post_json(
        harness,
        "/api/v1/tasks",
        &json!({
            "prompt": format!("Editor M18 mux setup: {title}"),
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
        }),
    )
    .await?;
    Ok(PostedTask {
        task_id: value["task_id"]
            .as_str()
            .context("task response did not include task_id")?
            .to_owned(),
        session_id: value["session_ids"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .context("task response did not include session id")?
            .to_owned(),
    })
}

async fn create_branch_for_task(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
) -> Result<String> {
    let snapshot = post_json(
        harness,
        "/api/v1/snapshots",
        &json!({
            "workspacePath": workspace,
            "sessionId": session_id,
            "branchId": Value::Null,
            "name": "m18-base",
        }),
    )
    .await?;
    let branch = post_json(
        harness,
        "/api/v1/branches",
        &json!({
            "fromSnapshot": snapshot["id"].as_str().context("snapshot id")?,
            "sessionId": session_id,
            "name": "m18-open-new",
        }),
    )
    .await?;
    branch["id"].as_str().map(ToOwned::to_owned).context("branch id")
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("POST {path} failed with {status}: {text}");
    }
    serde_json::from_str(&text).context("parsing daemon response")
}

struct EmacsScript<'a> {
    path: &'a Path,
    ah_bin: &'a str,
    client: &'a Path,
    daemon_base_url: &'a str,
    pid_file: &'a Path,
    tmux_tmp: &'a Path,
    ready_path: &'a Path,
    go_path: &'a Path,
    error_path: &'a Path,
    result_path: &'a Path,
    task_id: &'a str,
}

fn write_emacs_script(script: EmacsScript<'_>) -> Result<()> {
    std::fs::write(
        script.path,
        format!(
            r#"
(require 'json)
(condition-case err
    (progn
      (require 'agent-harbor)
      (setq agent-harbor-daemon-poll-interval 0.1)
      (setq agent-harbor-daemon-probe-timeout 5.0)
      (setq agent-harbor-daemon-url {daemon_base_url})
      (setq agent-harbor-mux-ah-command {ah_bin})
      (setq agent-harbor-mux-emacs-client-command {client})
      (setq agent-harbor-mux-emacs-client-args nil)
      (setenv "AH_WEBUI_PID_FILE" {pid_file})
      (setenv "AH_DAEMON_URL" {daemon_base_url})
      (setenv "TMUX_TMPDIR" {tmux_tmp})
      (agent-harbor)
      (let ((deadline (+ (float-time) 60.0)))
        (while (and (not (eq agent-harbor-daemon-state 'connected))
                    (< (float-time) deadline))
          (agent-harbor-sidebar-refresh)
          (accept-process-output nil 0.05)
          (sleep-for 0.05)))
      (unless (eq agent-harbor-daemon-state 'connected)
        (error "Agent Harbor daemon did not connect before mux setup: %s"
               (or agent-harbor-daemon-last-error "unknown error")))
      (agent-harbor-daemon-stop-monitor)
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-sidebar-refresh)
      (with-temp-file {ready_path} (insert "ready"))
      (let ((deadline (+ (float-time) 30.0)))
        (while (and (not (file-exists-p {go_path}))
                    (< (float-time) deadline))
          (sleep-for 0.05)))
      (unless (file-exists-p {go_path})
        (error "Timed out waiting for mux go signal"))
      (agent-harbor-sidebar-refresh)
      (unless (eq agent-harbor-daemon-state 'connected)
        (error "Agent Harbor daemon disconnected before mux dispatch: %s"
               (or agent-harbor-daemon-last-error "unknown error")))
      (setq agent-harbor-sidebar--selected-task-id {task_id})
      (let ((result (agent-harbor-open-in-new-instance {task_id})))
        (agent-harbor-sidebar-stop-refresh)
        (agent-harbor-daemon-stop-monitor)
        (with-temp-file {result_path}
          (insert (json-encode result)))))
  (error
   (with-temp-file {error_path}
     (insert (error-message-string err)))
   (signal (car err) (cdr err))))
"#,
            ah_bin = serde_json::to_string(script.ah_bin)?,
            client = serde_json::to_string(&script.client.to_string_lossy())?,
            daemon_base_url = serde_json::to_string(script.daemon_base_url)?,
            pid_file = serde_json::to_string(&script.pid_file.to_string_lossy())?,
            tmux_tmp = serde_json::to_string(&script.tmux_tmp.to_string_lossy())?,
            ready_path = serde_json::to_string(&script.ready_path.to_string_lossy())?,
            go_path = serde_json::to_string(&script.go_path.to_string_lossy())?,
            error_path = serde_json::to_string(&script.error_path.to_string_lossy())?,
            result_path = serde_json::to_string(&script.result_path.to_string_lossy())?,
            task_id = serde_json::to_string(script.task_id)?,
        ),
    )?;
    Ok(())
}

fn write_client_fixture(path: &Path, marker: &Path) -> Result<PathBuf> {
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\npwd > {}\nsleep 2\n",
            shell_quote(&marker.to_string_lossy())
        ),
    )?;
    make_executable(path)?;
    Ok(path.to_path_buf())
}

fn tmux(socket: &str, tmux_tmp: &Path) -> Command {
    let mut command = Command::new("tmux");
    command.env("TMUX_TMPDIR", tmux_tmp).args(["-L", socket]);
    command
}

fn list_tmux_windows(socket: &str, tmux_tmp: &Path, session: &str) -> Result<Vec<String>> {
    let output = tmux(socket, tmux_tmp)
        .args([
            "list-windows",
            "-t",
            session,
            "-F",
            "#{window_index}:#{window_name}",
        ])
        .output()
        .context("listing tmux windows")?;
    if !output.status.success() {
        bail!(
            "tmux list-windows failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().map(ToOwned::to_owned).collect())
}

fn wait_for_file(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("timed out waiting for {}", path.display())
}

fn wait_for_file_or_error(path: &Path, error_path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        if error_path.exists() {
            bail!(
                "{}",
                std::fs::read_to_string(error_path).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("timed out waiting for {}", path.display())
}

fn prepare_workspace(root: &Path, name: &str) -> Result<PathBuf> {
    let workspace = root.join(name);
    std::fs::create_dir_all(workspace.join("src"))?;
    std::fs::write(
        workspace.join("Cargo.toml"),
        "[package]\nname = \"m18\"\nversion = \"0.1.0\"\n",
    )?;
    std::fs::write(workspace.join("src/lib.rs"), "pub fn m18() {}\n")?;
    Ok(workspace)
}

fn resolve_workspace_binary(
    repo: &Path,
    binary_name: &str,
    _package_name: &str,
    env_name: &str,
) -> Result<String> {
    if let Ok(configured) = std::env::var(env_name) {
        ensure_executable(Path::new(&configured), env_name)?;
        return Ok(configured);
    }
    let cargo_env = format!("CARGO_BIN_EXE_{binary_name}");
    if let Some(configured) = std::env::var_os(&cargo_env).map(PathBuf::from) {
        ensure_executable(&configured, &cargo_env)?;
        return Ok(configured.to_string_lossy().into_owned());
    }
    // Honor CARGO_TARGET_DIR (relative values resolve against the repo root)
    // so a relocated build directory is still found.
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
    let candidate = target_dir
        .join("debug")
        .join(format!("{binary_name}{}", std::env::consts::EXE_SUFFIX));
    ensure_executable(&candidate, &format!("target/debug/{binary_name}"))?;
    Ok(candidate.to_string_lossy().into_owned())
}

fn ensure_executable(path: &Path, source: &str) -> Result<()> {
    let metadata = std::fs::metadata(path).with_context(|| {
        format!(
            "{source} must point to the prebuilt workspace binary at {}. \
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

fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}
