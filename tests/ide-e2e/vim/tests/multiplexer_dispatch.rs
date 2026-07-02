// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};

const NVIM_READY_TIMEOUT: Duration = Duration::from_secs(300);
const NVIM_STARTUP_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const NVIM_STARTUP_ATTEMPTS: usize = 2;

#[test]
fn neovim_ready_timeout_leaves_nextest_editor_headroom() {
    assert!(
        NVIM_READY_TIMEOUT < Duration::from_secs(360),
        "Neovim ready timeout must stay below the host-interactive-e2e nextest budget \
         so failures include zellij and Neovim diagnostics instead of SIGKILL"
    );
    assert!(
        NVIM_STARTUP_IDLE_TIMEOUT
            .checked_mul(NVIM_STARTUP_ATTEMPTS as u32)
            .expect("Neovim startup retry budget overflow")
            < NVIM_READY_TIMEOUT,
        "no-progress retries must preserve headroom inside the absolute ready timeout"
    );
}

#[tokio::test]
async fn scenario_neovim_open_new_instance_zellij() -> Result<()> {
    let zellij_version = Command::new("zellij")
        .arg("--version")
        .output()
        .context("zellij must be available in the dev shell for M18")?;
    if !zellij_version.status.success() {
        bail!(
            "zellij --version failed: {}",
            String::from_utf8_lossy(&zellij_version.stderr)
        );
    }

    let mut harness = ScenarioHarness::start(fixture_path("empty.yaml")).await?;
    harness.health_check().await?;

    let repo = repo_root()?;
    let tmp_dir = harness.evidence_dir().join("nvim-tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let ah_bin = resolve_workspace_binary(&repo, "ah", "ah-cli", "AH_BIN")?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let workspace = prepare_workspace(harness.evidence_dir(), "nvim-m18")?;
    let posted = post_task(&harness, "Neovim M18 mux dispatch", &workspace, &mock_agent).await?;
    let branch_id = create_branch_for_task(&harness, &workspace, &posted.session_id).await?;

    let marker = harness.evidence_dir().join("nvim-client-cwd.txt");
    let client = write_client_fixture(
        &harness.evidence_dir().join("nvim-client-fixture.sh"),
        &marker,
    )?;
    let ready_path = harness.evidence_dir().join("nvim-ready");
    let go_path = harness.evidence_dir().join("nvim-go");
    let error_path = harness.evidence_dir().join("nvim-error.txt");
    let result_path = harness.evidence_dir().join("nvim-mux-result.json");
    let trace_path = harness.evidence_dir().join("nvim-trace.log");
    let script = harness.evidence_dir().join("nvim-mux.lua");
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    write_neovim_script(NeovimScript {
        path: &script,
        plugin_dir: &plugin_dir,
        ah_bin: &ah_bin,
        client: &client,
        ready_path: &ready_path,
        go_path: &go_path,
        error_path: &error_path,
        result_path: &result_path,
        trace_path: &trace_path,
        task_id: &posted.task_id,
    })?;

    let socket_dir = short_socket_dir("zm18")?;
    let session = format!("ah-m18-nvim-{}", std::process::id());
    let _zellij_guard = ZellijSessionGuard::new(socket_dir.clone(), session.clone());
    start_zellij_fixture(&socket_dir, &session, &workspace).with_context(|| {
        format!(
            "starting zellij fixture\n{}",
            zellij_state(&socket_dir, &session)
        )
    })?;

    let ready_deadline = Instant::now() + NVIM_READY_TIMEOUT;
    let mut ready_nvim = None;
    let mut last_startup_failure = None;
    for attempt in 1..=NVIM_STARTUP_ATTEMPTS {
        let nvim_stdout = std::fs::File::create(
            harness.evidence_dir().join(format!("nvim-attempt-{attempt}.stdout.log")),
        )?;
        let nvim_stderr = std::fs::File::create(
            harness.evidence_dir().join(format!("nvim-attempt-{attempt}.stderr.log")),
        )?;
        let mut candidate = NvimChildGuard::spawn(
            tokio::process::Command::new("nvim")
                .args(["--headless", "--clean", "-u", "NONE", "-l"])
                .arg(&script)
                .current_dir(&workspace)
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
                .env("TMPDIR", &tmp_dir)
                .env("ZELLIJ", "0")
                .env("ZELLIJ_SESSION_NAME", &session)
                .env("ZELLIJ_TEST_SOCKET_DIR", &socket_dir)
                .env("ZELLIJ_CONFIG_FILE", zellij_config_file(&socket_dir))
                .stdout(Stdio::from(nvim_stdout))
                .stderr(Stdio::from(nvim_stderr)),
        )
        .context("launching Neovim mux driver")?;

        match wait_for_nvim_ready(&mut candidate, &ready_path, &trace_path, ready_deadline).await? {
            NvimReadyOutcome::Ready => {
                ready_nvim = Some(candidate);
                break;
            }
            NvimReadyOutcome::Stalled
                if attempt < NVIM_STARTUP_ATTEMPTS && Instant::now() < ready_deadline =>
            {
                last_startup_failure = Some("startup trace made no progress".to_string());
                candidate.terminate().await;
                let _ = std::fs::remove_file(&ready_path);
                continue;
            }
            outcome => {
                last_startup_failure = Some(match outcome {
                    NvimReadyOutcome::Exited(status) => format!("nvim exited early with {status}"),
                    NvimReadyOutcome::Stalled => "startup trace made no progress".to_string(),
                    NvimReadyOutcome::AbsoluteTimeout => {
                        "absolute ready timeout expired".to_string()
                    }
                    NvimReadyOutcome::Ready => unreachable!("handled above"),
                });
                candidate.terminate().await;
                break;
            }
        }
    }
    let mut nvim = ready_nvim.with_context(|| {
        format!(
            "waiting for Neovim ready gate after {} attempt(s): {}\n{}",
            NVIM_STARTUP_ATTEMPTS,
            last_startup_failure.as_deref().unwrap_or("unknown startup failure"),
            zellij_state(&socket_dir, &session)
        )
    })?;
    wait_for_zellij_layout(&socket_dir, &session, Duration::from_secs(10)).with_context(|| {
        format!(
            "checking zellij state before :AgentHarborOpenNew\n{}",
            zellij_state(&socket_dir, &session)
        )
    })?;
    std::fs::write(&go_path, b"go")?;
    wait_for_file_or_error(&result_path, &error_path, Duration::from_secs(30)).with_context(
        || {
            format!(
                "waiting for Neovim mux result\n{}",
                zellij_state(&socket_dir, &session)
            )
        },
    )?;
    nvim.wait(Duration::from_secs(15)).await.with_context(|| {
        format!(
            "waiting for Neovim mux driver to exit\n{}",
            zellij_state(&socket_dir, &session)
        )
    })?;
    wait_for_file(&marker, Duration::from_secs(30)).with_context(|| {
        format!(
            "waiting for client cwd marker\n{}",
            zellij_state(&socket_dir, &session)
        )
    })?;
    let result: Value = serde_json::from_str(&std::fs::read_to_string(&result_path)?)?;
    let marker_text = std::fs::read_to_string(&marker)?;
    let rooted = marker_text.lines().next().unwrap_or_default().to_string();
    let sessions = zellij_output(&socket_dir, &["list-sessions", "--short"])?;

    assert!(
        sessions.lines().any(|line| line.trim() == session),
        "real zellij session should still be listed: {sessions}"
    );
    assert!(
        marker_text.lines().any(|line| line == format!("ZELLIJ_SESSION_NAME={session}")),
        "client fixture should run inside the target zellij session; marker={marker_text:?}\n{}",
        zellij_state(&socket_dir, &session)
    );
    assert!(
        marker_text.lines().any(|line| line
            .strip_prefix("ZELLIJ_PANE_ID=")
            .is_some_and(|value| !value.is_empty())),
        "client fixture should receive a real zellij pane id; marker={marker_text:?}\n{}",
        zellij_state(&socket_dir, &session)
    );
    assert_eq!(
        result["host"], "zellij",
        "Neovim should detect zellij: {result}"
    );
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

    harness.shutdown().await?;
    Ok(())
}

struct NvimChildGuard {
    child: Option<tokio::process::Child>,
}

#[derive(Debug)]
enum NvimReadyOutcome {
    Ready,
    Stalled,
    Exited(String),
    AbsoluteTimeout,
}

async fn wait_for_nvim_ready(
    child: &mut NvimChildGuard,
    ready_path: &Path,
    trace_path: &Path,
    absolute_deadline: Instant,
) -> Result<NvimReadyOutcome> {
    let mut trace_size = std::fs::metadata(trace_path).map(|metadata| metadata.len()).unwrap_or(0);
    let mut idle_deadline = Instant::now() + NVIM_STARTUP_IDLE_TIMEOUT;

    loop {
        if ready_path.exists() {
            return Ok(NvimReadyOutcome::Ready);
        }
        if let Some(status) = child.try_status()? {
            return Ok(NvimReadyOutcome::Exited(status));
        }

        let now = Instant::now();
        if now >= absolute_deadline {
            return Ok(NvimReadyOutcome::AbsoluteTimeout);
        }

        let current_trace_size =
            std::fs::metadata(trace_path).map(|metadata| metadata.len()).unwrap_or(0);
        if current_trace_size != trace_size {
            trace_size = current_trace_size;
            idle_deadline = now + NVIM_STARTUP_IDLE_TIMEOUT;
        } else if now >= idle_deadline {
            return Ok(NvimReadyOutcome::Stalled);
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl NvimChildGuard {
    fn spawn(command: &mut tokio::process::Command) -> Result<Self> {
        let child = command.kill_on_drop(true).spawn().context("spawn nvim")?;
        Ok(Self { child: Some(child) })
    }

    fn try_status(&mut self) -> Result<Option<String>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(Some("already reaped".to_string()));
        };
        child
            .try_wait()
            .context("poll nvim status")
            .map(|status| status.map(|status| status.to_string()))
    }

    async fn terminate(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    async fn wait(&mut self, timeout: Duration) -> Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let status = match tokio::time::timeout(timeout, child.wait()).await {
            Ok(status) => status.context("wait for nvim")?,
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                bail!("nvim did not exit within {timeout:?}");
            }
        };
        ensure!(status.success(), "nvim exited with {status}");
        Ok(())
    }
}

impl Drop for NvimChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}

struct PostedTask {
    task_id: String,
    session_id: String,
}

async fn post_task(
    harness: &ScenarioHarness,
    title: &str,
    workspace: &Path,
    mock_agent: &str,
) -> Result<PostedTask> {
    let evidence_dir = harness.evidence_dir().join("nvim-m18-agent");
    std::fs::create_dir_all(&evidence_dir)
        .with_context(|| format!("creating {}", evidence_dir.display()))?;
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
                "acpStdioLaunchCommand": {
                    "binary": mock_agent,
                    "args": [
                        "--scenario",
                        harness.scenario_path(),
                        "--disable-follower",
                        "--grace-period-ms",
                        "0",
                        "--log-file",
                        evidence_dir.join("mock-agent.log"),
                        "--log-level",
                        "debug"
                    ]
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

struct NeovimScript<'a> {
    path: &'a Path,
    plugin_dir: &'a Path,
    ah_bin: &'a str,
    client: &'a Path,
    ready_path: &'a Path,
    go_path: &'a Path,
    error_path: &'a Path,
    result_path: &'a Path,
    trace_path: &'a Path,
    task_id: &'a str,
}

fn write_neovim_script(script: NeovimScript<'_>) -> Result<()> {
    std::fs::write(
        script.path,
        format!(
            r#"
vim.opt.runtimepath:prepend({plugin_dir})
local function trace(message)
  vim.fn.writefile({{ os.date("!%Y-%m-%dT%H:%M:%SZ") .. " " .. tostring(message) }}, {trace_path}, "a")
end
local ok, err = pcall(function()
	  local uv = vim.uv or vim.loop
	  trace("setup-start")
	  trace("require-agent-harbor-start")
	  local ah = require("agent-harbor")
	  trace("require-agent-harbor-complete")
	  trace("setup-call-start")
	  ah.setup({{
	    daemon = {{ poll_interval_ms = 100, probe_timeout_ms = 5000, auto_start = false }},
	    panel = {{ refresh_interval_ms = 100, history_limit = 50, mode = "split" }},
    mux = {{
      ah_command = {ah_bin},
      nvim_client_command = {client},
      nvim_client_args = {{}},
      open_new_mode = "mux",
    }},
	  }})
	  trace("setup-complete")
  vim.cmd("AgentHarbor")
  trace("panel-opened")
  local daemon = require("agent-harbor.daemon")
  local panel = require("agent-harbor.panel")
  for _ = 1, 600 do
    panel.refresh()
    if daemon.state == "connected" then
      break
    end
    uv.sleep(50)
  end
  if daemon.state ~= "connected" then
    error("Agent Harbor daemon did not connect before mux setup: " .. tostring(daemon.last_error))
  end
  trace("daemon-connected")
  -- This test exercises mux branch/workspace resolution, not panel history
  -- hydration. `mux.open_new(task_id)` resolves explicit task ids through the
  -- daemon when needed; seed the cache with the selected id so a slow history
  -- refresh cannot block the readiness gate under full-suite load.
  panel.state.tasks = {{ {{ id = {task_id} }} }}
  trace("task-cache-seeded")
  panel.select_task({task_id})
  vim.fn.writefile({{ "ready" }}, {ready_path})
  trace("ready-written")
  local go_seen = false
  for _ = 1, 200 do
    if vim.fn.filereadable({go_path}) == 1 then
      go_seen = true
      break
    end
    uv.sleep(50)
  end
  if not go_seen then
    error("Timed out waiting for mux go signal")
  end
  trace("go-seen")
  if daemon.state ~= "connected" then
    error("Agent Harbor daemon disconnected before mux dispatch: " .. tostring(daemon.last_error))
  end
  trace("open-new-start")
  local result = require("agent-harbor.mux").open_new({task_id})
  trace("open-new-complete")
  vim.fn.writefile({{ vim.json.encode(result) }}, {result_path})
  trace("result-written")
  panel.stop_refresh()
  daemon.stop_monitor()
end)
if not ok then
  trace("error: " .. tostring(err))
  vim.fn.writefile({{ tostring(err) }}, {error_path})
  error(err)
end
os.exit(0)
"#,
            plugin_dir = serde_json::to_string(&script.plugin_dir.to_string_lossy())?,
            ah_bin = serde_json::to_string(script.ah_bin)?,
            client = serde_json::to_string(&script.client.to_string_lossy())?,
            ready_path = serde_json::to_string(&script.ready_path.to_string_lossy())?,
            go_path = serde_json::to_string(&script.go_path.to_string_lossy())?,
            error_path = serde_json::to_string(&script.error_path.to_string_lossy())?,
            result_path = serde_json::to_string(&script.result_path.to_string_lossy())?,
            trace_path = serde_json::to_string(&script.trace_path.to_string_lossy())?,
            task_id = serde_json::to_string(script.task_id)?,
        ),
    )?;
    Ok(())
}

fn write_client_fixture(path: &Path, marker: &Path) -> Result<PathBuf> {
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\nmarker={}\ntmp=\"$marker.$$\"\n{{ pwd; env | grep '^ZELLIJ' | sort; }} > \"$tmp\"\nmv \"$tmp\" \"$marker\"\nsleep 15\n",
            shell_quote(&marker.to_string_lossy())
        ),
    )?;
    make_executable(path)?;
    Ok(path.to_path_buf())
}

struct ZellijSessionGuard {
    socket_dir: PathBuf,
    session: String,
}

impl ZellijSessionGuard {
    fn new(socket_dir: PathBuf, session: String) -> Self {
        Self {
            socket_dir,
            session,
        }
    }
}

impl Drop for ZellijSessionGuard {
    fn drop(&mut self) {
        cleanup_zellij_session(&self.socket_dir, &self.session);
    }
}

fn cleanup_zellij_session(socket_dir: &Path, session: &str) {
    let _ = zellij(socket_dir).args(["kill-session", session]).output();
    let _ = zellij(socket_dir).args(["delete-session", session, "--force"]).output();
}

fn start_zellij_fixture(socket_dir: &Path, session: &str, cwd: &Path) -> Result<()> {
    cleanup_zellij_session(socket_dir, session);

    let output = zellij(socket_dir)
        .args(["attach", "--create-background", session])
        .output()
        .context("creating zellij background session")?;
    if !output.status.success() {
        bail!(
            "zellij attach --create-background failed:\n{}",
            format_command_output(&output)
        );
    }
    wait_for_zellij_session(socket_dir, session, Duration::from_secs(10))?;
    wait_for_zellij_layout(socket_dir, session, Duration::from_secs(10))?;
    wait_for_zellij_session(socket_dir, session, Duration::from_secs(2)).with_context(|| {
        format!(
            "zellij session did not stay alive after layout probe: cwd={}",
            cwd.display()
        )
    })?;
    Ok(())
}

/// Write (idempotently) a minimal zellij config under SOCKET_DIR that suppresses
/// the startup-tips and release-notes panes, and return its path.
///
/// zellij 0.43+ opens an "About Zellij" / startup-tips plugin pane on new
/// sessions by default; that extra pane breaks the fixture's layout probe and
/// the mux dispatch result. Pointing every zellij invocation at this config via
/// ZELLIJ_CONFIG_FILE keeps the session to the panes the test actually creates.
fn zellij_config_file(socket_dir: &Path) -> PathBuf {
    let path = socket_dir.join("ah-zellij-config.kdl");
    if !path.exists() {
        let _ = std::fs::create_dir_all(socket_dir);
        let _ = std::fs::write(&path, "show_startup_tips false\nshow_release_notes false\n");
    }
    path
}

fn zellij(socket_dir: &Path) -> Command {
    let mut command = Command::new("zellij");
    // Keep test zellij servers in their own socket namespace. Zellij itself
    // reads ZELLIJ_SOCKET_DIR, while Agent Harbor's zellij launcher reads
    // ZELLIJ_TEST_SOCKET_DIR and maps it back to ZELLIJ_SOCKET_DIR for child
    // commands. Setting both prevents tests from attaching to the user's
    // zellij server and prevents concurrent suite runs from seeing each other.
    command
        .env("ZELLIJ_SOCKET_DIR", socket_dir)
        .env("ZELLIJ_TEST_SOCKET_DIR", socket_dir)
        .env("ZELLIJ_CONFIG_FILE", zellij_config_file(socket_dir))
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    command
}

fn zellij_output(socket_dir: &Path, args: &[&str]) -> Result<String> {
    let output = zellij(socket_dir).args(args).output()?;
    if !output.status.success() {
        bail!(
            "zellij {} failed:\n{}",
            args.join(" "),
            format_command_output(&output)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn wait_for_zellij_session(socket_dir: &Path, session: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let mut last_listing = String::new();
    while Instant::now() < deadline {
        match zellij_output(socket_dir, &["list-sessions", "--short"]) {
            Ok(listing) => {
                if listing.lines().any(|line| line.trim() == session) {
                    return Ok(());
                }
                last_listing = listing;
            }
            Err(error) => {
                last_listing = error.to_string();
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!(
        "timed out waiting for zellij session {session}; last listing: {last_listing}\n{}",
        zellij_state(socket_dir, session)
    )
}

fn wait_for_zellij_layout(socket_dir: &Path, session: &str, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let mut last_error = String::new();
    while Instant::now() < deadline {
        match dump_zellij_layout(socket_dir, session) {
            Ok(layout) => return Ok(layout),
            Err(error) => last_error = error.to_string(),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!(
        "timed out waiting for zellij layout for {session}: {last_error}\n{}",
        zellij_state(socket_dir, session)
    )
}

fn dump_zellij_layout(socket_dir: &Path, session: &str) -> Result<String> {
    zellij_output(socket_dir, &["--session", session, "action", "dump-layout"])
}

fn zellij_state(socket_dir: &Path, session: &str) -> String {
    let list = zellij_command_report(socket_dir, &["list-sessions", "--short"]);
    let layout =
        zellij_command_report(socket_dir, &["--session", session, "action", "dump-layout"]);
    format!(
        "zellij state: socket_dir={} session={}\n[list-sessions --short]\n{}\n[dump-layout]\n{}",
        socket_dir.display(),
        session,
        list,
        layout
    )
}

fn zellij_command_report(socket_dir: &Path, args: &[&str]) -> String {
    match zellij(socket_dir).args(args).output() {
        Ok(output) => format!(
            "$ zellij {}\n{}",
            args.join(" "),
            format_command_output(&output)
        ),
        Err(error) => format!("$ zellij {}\nfailed to execute: {error}", args.join(" ")),
    }
}

fn format_command_output(output: &std::process::Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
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

fn short_socket_dir(prefix: &str) -> Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let base = short_socket_base_dir();
    // Unix-domain socket paths have a small platform limit. Use a short base,
    // but still create a test-owned directory that is unique per process and
    // per helper call so parallel tests cannot cross-fire through zellij.
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("{prefix}-{}-{counter}", std::process::id()));
    ensure!(
        dir.as_os_str().len() < 80,
        "zellij socket directory must leave room for zellij's socket suffix: {}",
        dir.display()
    );
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn short_socket_base_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let path = PathBuf::from(runtime_dir);
        if path.is_dir() && path.as_os_str().len() < 64 {
            return path;
        }
    }

    if cfg!(target_os = "linux") {
        if let Ok(uid) = std::env::var("UID") {
            let path = PathBuf::from(format!("/run/user/{uid}"));
            if path.is_dir() && path.as_os_str().len() < 64 {
                return path;
            }
        }
    }

    PathBuf::from("/tmp")
}

#[test]
fn zellij_socket_dir_stays_below_unix_socket_limit() -> Result<()> {
    let dir = short_socket_dir("zm18-test")?;
    assert!(
        dir.as_os_str().len() < 80,
        "socket dir should be short enough for zellij IPC sockets: {}",
        dir.display()
    );
    Ok(())
}

fn resolve_workspace_binary(
    repo: &Path,
    binary_name: &str,
    package_name: &str,
    env_name: &str,
) -> Result<String> {
    if let Ok(configured) = std::env::var(env_name) {
        ensure_executable(Path::new(&configured), env_name, package_name, binary_name)?;
        return Ok(configured);
    }
    let cargo_env = format!("CARGO_BIN_EXE_{binary_name}");
    if let Some(configured) = std::env::var_os(&cargo_env).map(PathBuf::from) {
        ensure_executable(&configured, &cargo_env, package_name, binary_name)?;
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
    ensure_executable(
        &candidate,
        &format!("target/debug/{binary_name}"),
        package_name,
        binary_name,
    )?;
    Ok(candidate.to_string_lossy().into_owned())
}

fn ensure_executable(
    path: &Path,
    source: &str,
    package_name: &str,
    binary_name: &str,
) -> Result<()> {
    let metadata = std::fs::metadata(path).with_context(|| {
        format!(
            "{source} must point to the prebuilt `{binary_name}` binary at {}. \
             Run `just test-rust` or `cargo build -p {package_name} --bin {binary_name}` before this test.",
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
