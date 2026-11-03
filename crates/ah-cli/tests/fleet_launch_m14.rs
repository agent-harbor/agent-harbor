// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Self-Hosted-Fleet M14: launching on the fleet from the workstation
//! (`specs/Self-Hosted-Fleet.md` §3.8).
//!
//! * `test_agent_launchers_and_session_new_place_on_fleet_server` — `ah claude`
//!   (one per-agent launcher; they share one implementation,
//!   `agent_launchers::AgentLaunch`) and `ah session new`, each addressed with
//!   `--server <catalog name>` and `--executor` / `--requires`, create the
//!   session on the catalog hub with the catalog entry's API key (the request
//!   arrives at the hub presenting the `ApiKey` scheme), and it runs on the
//!   chosen enrolled executor.
//! * `test_daemon_launches_fleet_tasks_on_chosen_executor` — the local daemon
//!   creates a task with a fleet target on the hub over its pooled
//!   connection: from its REST API (what the local WebUI posts, a task
//!   labelled `agentHarbor.server`) and from its control socket (what the
//!   TUI's `LaunchTask` with a Fleet choice sends). Each runs on the chosen
//!   executor and appears in the daemon's index of remote sessions with its
//!   origin. The REST API also lists the connected servers and their
//!   executors (the WebUI's pickers) and the control socket the Fleet
//!   choices (the TUI's picker).
//! * `test_attach_reaches_session_on_daemon_enrolled_executor` —
//!   `ah session attach --server <name>` against an `ah server start` hub
//!   repaints and drives the PTY of a session placed on an executor enrolled
//!   through the enrollment daemon (`ah server enrollment-agent`), whose
//!   fleet connection now serves the attach stream; so do `--split` and
//!   `--running` in a private tmux server.
//! * `test_executor_summary_counts_enrolled_single_user` — the executor
//!   summary of a single-user hub counts a healthy enrolled executor, by the
//!   operating system it advertises.
//! * `test_no_repo_task_gets_scratch_workspace` — a task without a
//!   repository starts in a scratch workspace created for it: on the hub
//!   itself, and on an enrolled executor it is placed on.
//!
//! Nothing is faked (`common/oss_hub_harness.rs`): a real `ah server start`
//! hub process, real `ah server enrollment-agent` executor processes enrolled
//! through `ah enroll install`, the real CLI, and a real `ah daemon serve` in
//! this process for the workstation (`common/workstation_harness.rs`). The
//! only stand-in is the agent binary each executor finds on its `PATH`, a
//! script named after the agent that records where it ran. Between a client
//! and the hub sits the recording proxy
//! (`crates/ah-server/tests/common/recording_proxy.rs`), which records each
//! request's credential scheme (never the credential). Assertions are made
//! where things arrive: the hub's database (`hosted_executor_assignments`,
//! `sessions`), the executor's run marker and log, the proxy's record.
//!
//! Each test writes its own log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) in every failure message.

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;
#[path = "../../ah-server/tests/common/recording_proxy.rs"]
mod recording_proxy;
#[path = "common/workstation_harness.rs"]
mod workstation_harness;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use oss_hub_harness::{ChildGuard, ExecutorHost, Hub, TestLog, ah_bin, server_db};
use recording_proxy::RecordingProxy;
use workstation_harness::{SERVER_NAME, Workstation};

const SUITE: &str = "fleet-launch-m14";

/// The agent every launch asks for; each executor's stand-in is named so.
const AGENT: &str = "claude";

/// A placed session reaching its executor and running there on a loaded host.
const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// How long an attach may take to paint, or a typed line to come back.
const PAINT_TIMEOUT: Duration = Duration::from_secs(120);

// =============================================================================
// Executors
// =============================================================================

/// One enrolled, connected executor of the hub.
struct Enrolled {
    executor_id: String,
    /// Where its stand-in agent records each run (one line per run).
    marker: PathBuf,
    /// Its enrollment daemon's own log.
    daemon_log: PathBuf,
    /// The directory its sessions' recorder sockets are bound in.
    socket_dir: PathBuf,
    /// The root its scratch workspaces are created under.
    scratch_root: PathBuf,
    _daemon: ChildGuard,
}

/// The stand-in agent script: record `<display id>\t<$PWD>\t<pwd -P>` in
/// `marker`, then run `body`. A `--version` probe (the hub's own launcher asks
/// before it runs the agent) is answered and not recorded.
fn stand_in_agent(display_id: &str, marker: &Path, body: &str) -> String {
    format!(
        "#!/bin/sh\ncase \"$1\" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\nprintf '%s\\t%s\\t%s\\n' '{display_id}' \"$PWD\" \"$(pwd -P)\" >> '{}'\n{body}\n",
        marker.display()
    )
}

/// `PATH` with `bin_dir` first.
fn path_with(bin_dir: &Path) -> OsString {
    let mut path = OsString::from(bin_dir.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    path
}

/// Enroll an executor with a freshly minted token, start its enrollment
/// daemon with the stand-in agent running `body` (and `manifest`, when
/// given), and wait until the hub holds its gateway lease.
async fn enroll(
    hub: &Hub,
    root: &Path,
    display_id: &str,
    body: &str,
    manifest: Option<&str>,
    log: &mut TestLog,
) -> Result<Enrolled> {
    let host = ExecutorHost::under(root, display_id)?;
    let (token, executor_id) = hub.mint_token(display_id).await?;
    let token_file = root.join(format!("{display_id}.token"));
    std::fs::write(&token_file, format!("{token}\n"))?;
    host.enroll_install(hub, &token_file, log)?;

    let bin_dir = root.join(display_id).join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let marker = root.join(format!("{display_id}.ran"));
    ah_test_process_tree::write_executable(
        bin_dir.join(AGENT),
        stand_in_agent(display_id, &marker, body),
    )?;
    // Short and private: a Unix socket path is at most 108 bytes.
    let socket_dir = oss_hub_harness_socket_dir(display_id)?;
    let scratch_root = root.join(display_id).join("scratch");
    let manifest_path = root.join(format!("{display_id}.features.yaml"));
    if let Some(contents) = manifest {
        std::fs::write(&manifest_path, contents)?;
    }
    let label = format!("enrollment-agent-{display_id}");
    // The path `spawn_daemon` gives the daemon's `AH_LOG_FILE`.
    let daemon_log = log.process_log(&label);
    let daemon = host.spawn_daemon(
        log,
        &label,
        &[
            ("PATH", path_with(&bin_dir)),
            (
                "AH_EXECUTOR_FEATURES_MANIFEST",
                manifest_path.into_os_string(),
            ),
            // The operator's served roots (Executor-Enrollment.md §6.9): the
            // placed sessions' working directories are under the test root.
            ("AH_EXECUTOR_WORKSPACE_ROOTS", root.as_os_str().to_owned()),
            ("AH_SOCKET_DIR", socket_dir.clone().into_os_string()),
            (
                "AH_SCRATCH_WORKSPACES_DIR",
                scratch_root.clone().into_os_string(),
            ),
        ],
    )?;
    oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, log).await?;
    Ok(Enrolled {
        executor_id,
        marker,
        daemon_log,
        socket_dir,
        scratch_root,
        _daemon: daemon,
    })
}

/// A fresh short directory under `/tmp` for one executor's recorder sockets.
fn oss_hub_harness_socket_dir(label: &str) -> Result<PathBuf> {
    let dir = tempfile::Builder::new()
        .prefix(&format!("m14-{}-", &label[..label.len().min(8)]))
        .tempdir_in("/tmp")?
        .keep();
    Ok(std::fs::canonicalize(&dir)?)
}

/// The runs an executor's stand-in recorded: `(display id, $PWD, pwd -P)`.
fn runs(marker: &Path) -> Vec<(String, String, String)> {
    std::fs::read_to_string(marker)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            Some((
                fields.next()?.to_string(),
                fields.next()?.to_string(),
                fields.next()?.to_string(),
            ))
        })
        .collect()
}

/// Wait until `executor`'s stand-in has run `expected` times.
async fn wait_for_runs(executor: &Enrolled, expected: usize, log: &TestLog) -> Result<()> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    while runs(&executor.marker).len() < expected {
        ensure!(
            Instant::now() < deadline,
            "executor {} never ran its placed session (runs={:?}); {}",
            executor.executor_id,
            runs(&executor.marker),
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

// =============================================================================
// The hub's own record
// =============================================================================

/// The executor the hub placed `session_id` on.
async fn placed_executor(db_path: &Path, session_id: &str) -> Result<Option<String>> {
    let pool = server_db(db_path).await?;
    let row: Option<(String,)> =
        sqlx::query_as("SELECT executor_id FROM hosted_executor_assignments WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&pool)
            .await
            .context("query hosted_executor_assignments")?;
    pool.close().await;
    Ok(row.map(|row| row.0))
}

/// The status the hub records for `session_id`.
async fn hub_status(db_path: &Path, session_id: &str) -> Result<Option<String>> {
    let pool = server_db(db_path).await?;
    let row: Option<(String,)> = sqlx::query_as("SELECT status FROM sessions WHERE id = ?")
        .bind(session_id)
        .fetch_optional(&pool)
        .await
        .context("query session status")?;
    pool.close().await;
    Ok(row.map(|row| row.0))
}

/// Wait until the hub records `session_id` in a status `accept` takes; fail
/// on a terminal status it does not take.
async fn wait_for_status(
    hub: &Hub,
    session_id: &str,
    accept: impl Fn(&str) -> bool,
    log: &mut TestLog,
) -> Result<String> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        match hub_status(&hub.db_path, session_id).await? {
            Some(status) if accept(&status) => {
                log.record(format!("session {session_id} is {status}"));
                return Ok(status);
            }
            Some(status) if matches!(status.as_str(), "failed" | "cancelled" | "stopped") => {
                bail!("session {session_id} ended {status}; {}", log.context())
            }
            other => last = other,
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "session {session_id} never reached the expected status (last {last:?}); {}",
        log.context()
    )
}

/// The first session id of a `CreateTaskResponse`.
fn session_id_of(response: &serde_json::Value, log: &TestLog) -> Result<String> {
    response["session_ids"]
        .as_array()
        .or_else(|| response["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .with_context(|| format!("no session id in {response}; {}", log.context()))
}

// =============================================================================
// A client machine that knows the hub only as a catalog entry
// =============================================================================

/// A HOME whose catalog names the hub (through `url`) with its API key in an
/// `api_key_file`; no `AH_API_KEY`, no `--api-base-url` anywhere.
struct CatalogClient {
    home: PathBuf,
    workspace: PathBuf,
}

/// One finished `ah` run.
struct Outcome {
    success: bool,
    stdout: String,
    stderr: String,
}

impl CatalogClient {
    fn new(root: &Path, url: &str, api_key: &str, log: &mut TestLog) -> Result<Self> {
        let home = root.join("client-home");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&workspace)?;
        let key_file = home.join("hub.apikey");
        std::fs::write(&key_file, format!("{api_key}\n"))?;
        let client = Self { home, workspace };
        let key_path = key_file.to_string_lossy().into_owned();
        let added = client.run(
            &[
                "servers",
                "add",
                SERVER_NAME,
                url,
                "--api-key-file",
                &key_path,
            ],
            "servers-add",
            log,
        )?;
        ensure!(
            added.success,
            "ah servers add: {}; {}",
            added.stderr,
            log.context()
        );
        Ok(client)
    }

    fn command(&self, log: &mut TestLog, label: &str) -> Command {
        let mut command = Command::new(ah_bin());
        command
            .current_dir(&self.workspace)
            .env("HOME", &self.home)
            .env("AH_HOME", self.home.join(".ah"))
            .env("AH_LOG_FILE", log.process_log(label))
            .env("RUST_LOG", "info")
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_SERVERS_CONFIG")
            .env_remove("AH_DAEMON_PID_FILE")
            .env_remove("AH_DAEMON_CONTROL_SOCK")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str], label: &str, log: &mut TestLog) -> Result<Outcome> {
        let output = self
            .command(log, label)
            .args(args)
            .output()
            .with_context(|| format!("run ah {args:?}"))?;
        let outcome = Outcome {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.record(format!(
            "ah {args:?}: success={} stdout={} stderr={}",
            outcome.success, outcome.stdout, outcome.stderr
        ));
        Ok(outcome)
    }

    /// Run a launch that prints its `CreateTaskResponse` as JSON and return
    /// the created session.
    fn launch(&self, args: &[&str], label: &str, log: &mut TestLog) -> Result<String> {
        let outcome = self.run(args, label, log)?;
        ensure!(
            outcome.success,
            "ah {args:?} failed: {}; {}",
            outcome.stderr,
            log.context()
        );
        let response: serde_json::Value = serde_json::from_str(outcome.stdout.trim())
            .with_context(|| format!("decode the CreateTaskResponse; {}", log.context()))?;
        session_id_of(&response, log)
    }
}

/// The `os.*` feature this host's probe reports.
fn host_os_feature() -> String {
    format!("os.{}", std::env::consts::OS)
}

// =============================================================================
// test_agent_launchers_and_session_new_place_on_fleet_server
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_agent_launchers_and_session_new_place_on_fleet_server() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_agent_launchers_and_session_new_place_on_fleet_server",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m14")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;

    // `m14-exec-a` sorts first and has its OS feature withdrawn by the
    // operator; `m14-exec-b` advertises it usable. A placement that ignored
    // `--requires` and took the first candidate would pick the wrong one.
    let withdrawn = format!(
        "overrides:\n  - name: {}\n    health:\n      unavailable:\n        reason: \"withdrawn for the M14 test\"\n",
        host_os_feature()
    );
    let exec_a = enroll(
        &hub,
        root,
        "m14-exec-a",
        "exit 0",
        Some(&withdrawn),
        &mut log,
    )
    .await?;
    let exec_b = enroll(&hub, root, "m14-exec-b", "exit 0", None, &mut log).await?;
    ensure!(
        exec_a.executor_id < exec_b.executor_id,
        "exec-a sorts first"
    );

    // The client reaches the hub through the recording proxy, by catalog name.
    let proxy = RecordingProxy::start(&hub.rest_base());
    let client = CatalogClient::new(root, &proxy.url(), &hub.api_key, &mut log)?;
    let workspace = client.workspace.to_string_lossy().into_owned();

    // `ah claude --server hub --executor <a>`.
    let launched = client.launch(
        &[
            AGENT,
            "--server",
            SERVER_NAME,
            "--executor",
            &exec_a.executor_id,
            "--non-interactive",
            "Self-Hosted-Fleet M14 launcher probe",
            "--output-format",
            "json",
            "--cwd",
            &workspace,
        ],
        "ah-claude",
        &mut log,
    )?;
    assert_eq!(
        placed_executor(&hub.db_path, &launched).await?.as_deref(),
        Some(exec_a.executor_id.as_str()),
        "ah claude --executor placed the session on that executor; {}",
        log.context()
    );
    wait_for_runs(&exec_a, 1, &log).await?;
    wait_for_status(&hub, &launched, |status| status == "completed", &mut log).await?;
    assert!(
        runs(&exec_b.marker).is_empty(),
        "nothing ran on the other executor; {}",
        log.context()
    );

    // `ah session new --server hub --requires <os feature>`.
    let os_feature = host_os_feature();
    let created = client.launch(
        &[
            "session",
            "new",
            "--agent",
            AGENT,
            "--server",
            SERVER_NAME,
            "--requires",
            &os_feature,
            "--non-interactive",
            "Self-Hosted-Fleet M14 session-new probe",
            "--output-format",
            "json",
            "--cwd",
            &workspace,
        ],
        "ah-session-new",
        &mut log,
    )?;
    assert_eq!(
        placed_executor(&hub.db_path, &created).await?.as_deref(),
        Some(exec_b.executor_id.as_str()),
        "ah session new --requires placed the session on the matching executor; {}",
        log.context()
    );
    wait_for_runs(&exec_b, 1, &log).await?;
    wait_for_status(&hub, &created, |status| status == "completed", &mut log).await?;
    assert_eq!(runs(&exec_a.marker).len(), 1, "{}", log.context());

    // Server side: both tasks were created at the hub, through the catalog
    // URL, presenting the catalog entry's API key.
    let creates = proxy.requests_to("POST", "/api/v1/tasks");
    log.record(format!("task creations at the hub: {creates:?}"));
    assert_eq!(creates.len(), 2, "{creates:?}; {}", log.context());
    assert!(
        creates.iter().all(|request| request.auth_scheme.as_deref() == Some("ApiKey")),
        "each launch presented the catalog entry's API key: {creates:?}; {}",
        log.context()
    );
    let logged = std::fs::read_to_string(log.path()).unwrap_or_default();
    assert!(!logged.contains(&hub.api_key), "the key is never logged");

    proxy.cut().await;
    drop(exec_a);
    drop(exec_b);
    server.stop();
    log.record("passed");
    Ok(())
}

// =============================================================================
// test_daemon_launches_fleet_tasks_on_chosen_executor
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_daemon_launches_fleet_tasks_on_chosen_executor() -> Result<()> {
    use ah_core::task_manager::{TaskLaunchParams, TaskLaunchResult, TaskManager as _};

    let mut log = TestLog::create(SUITE, "test_daemon_launches_fleet_tasks_on_chosen_executor")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m14d")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    let exec_a = enroll(&hub, root, "m14-daemon-a", "exit 0", None, &mut log).await?;
    let exec_b = enroll(&hub, root, "m14-daemon-b", "exit 0", None, &mut log).await?;

    let proxy = RecordingProxy::start(&hub.rest_base());
    let workstation = Workstation::start(root, &proxy.url(), &hub.api_key, &mut log).await?;
    let rest = workstation.rest_url()?;
    let http = reqwest::Client::builder().no_proxy().build()?;

    // The pickers: the connected servers, and the hub's executors.
    let servers: serde_json::Value =
        http.get(format!("{rest}/api/v1/fleet/servers")).send().await?.json().await?;
    log.record(format!("fleet servers: {servers}"));
    let hub_row = servers["servers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == SERVER_NAME))
        .with_context(|| format!("the hub is listed: {servers}; {}", log.context()))?;
    assert_eq!(hub_row["state"], "online", "{servers}");
    let executors: serde_json::Value = http
        .get(format!(
            "{rest}/api/v1/fleet/servers/{SERVER_NAME}/executors"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let ids: Vec<&str> = executors["items"]
        .as_array()
        .context("items")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    log.record(format!("the hub's executors through the daemon: {ids:?}"));
    for executor in [&exec_a, &exec_b] {
        ensure!(
            ids.contains(&executor.executor_id.as_str()),
            "{} is listed: {ids:?}; {}",
            executor.executor_id,
            log.context()
        );
    }

    // --- the local WebUI's create: a task labelled with the server ---------
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let created = http
        .post(format!("{rest}/api/v1/tasks"))
        .json(&serde_json::json!({
            "prompt": "Self-Hosted-Fleet M14 WebUI-shaped launch",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "agents": [{"type": AGENT, "version": "latest"}],
            "output": {"format": "text", "flavor": "native"},
            "workspace_path": workspace.to_string_lossy(),
            "labels": {
                "agentHarbor.server": SERVER_NAME,
                "agentHarbor.executorId": exec_b.executor_id,
            },
        }))
        .send()
        .await?;
    let status = created.status();
    let body = created.text().await.unwrap_or_default();
    log.record(format!("POST /api/v1/tasks at the daemon: {status} {body}"));
    ensure!(
        status.as_u16() == 201,
        "the daemon creates the task on the hub: {status} {body}; {}",
        log.context()
    );
    let response: serde_json::Value = serde_json::from_str(&body)?;
    let rest_session = session_id_of(&response, &log)?;
    assert_eq!(
        response["origins"][0]["server"], SERVER_NAME,
        "the response names the session's origin: {response}"
    );
    assert_eq!(
        response["origins"][0]["executorId"],
        exec_b.executor_id.as_str(),
        "{response}"
    );
    assert_eq!(
        placed_executor(&hub.db_path, &rest_session).await?.as_deref(),
        Some(exec_b.executor_id.as_str()),
        "the hub placed it on the chosen executor; {}",
        log.context()
    );
    wait_for_runs(&exec_b, 1, &log).await?;

    // --- the TUI's launch: a Fleet choice on the control socket -----------
    let stream = ah_ipc::connect(&workstation.control_sock).await.context("control socket")?;
    let manager = ah_server::rpc::client::RpcTaskManager::connect(stream).await?;
    let choices = manager.fleet_target_choices().await;
    log.record(format!("fleet choices: {choices:?}"));
    let choice = format!("{SERVER_NAME}/{}", exec_a.executor_id);
    ensure!(
        choices.contains(&choice),
        "the TUI is offered {choice}: {choices:?}; {}",
        log.context()
    );
    let params = TaskLaunchParams::builder()
        .starting_point(ah_core::task_manager::StartingPoint::RepositoryBranch {
            repository: workspace.to_string_lossy().into_owned(),
            branch: "main".to_string(),
        })
        .working_copy_mode(ah_core::WorkingCopyMode::InPlace)
        .description("Self-Hosted-Fleet M14 TUI-shaped launch".to_string())
        .agents(vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(ah_domain_types::AgentSoftware::Claude)
        .task_id(uuid::Uuid::new_v4().to_string())
        .fleet(choice.clone())
        .build()
        .map_err(|error| anyhow::anyhow!("build TaskLaunchParams: {error}"))?;
    let launched = manager.launch_task(params).await;
    log.record(format!("LaunchTask with fleet {choice}: {launched:?}"));
    let TaskLaunchResult::Success { session_ids, .. } = launched else {
        bail!("the fleet launch failed: {launched:?}; {}", log.context());
    };
    let tui_session = session_ids.first().cloned().context("a session")?;
    assert_eq!(
        placed_executor(&hub.db_path, &tui_session).await?.as_deref(),
        Some(exec_a.executor_id.as_str()),
        "the hub placed the TUI's launch on the chosen executor; {}",
        log.context()
    );
    wait_for_runs(&exec_a, 1, &log).await?;

    // Both appear in the daemon's index with their origin.
    for (session, executor) in [(&rest_session, &exec_b), (&tui_session, &exec_a)] {
        let deadline = Instant::now() + RUN_TIMEOUT;
        loop {
            if let Some(entry) = workstation.entry(session).await {
                if entry.executor.as_deref() == Some(executor.executor_id.as_str()) {
                    log.record(format!("index: {entry:?}"));
                    assert_eq!(entry.server, SERVER_NAME);
                    break;
                }
            }
            ensure!(
                Instant::now() < deadline,
                "the daemon's index never listed {session} on {}; {}",
                executor.executor_id,
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    // Server side: both creations rode the daemon's pooled connection with
    // the catalog entry's API key.
    let pooled = proxy
        .connection_of(ah_rest_api_contract::SESSION_LIFECYCLE_EVENTS_PATH)
        .context("the daemon follows the hub's feed")?;
    let creates = proxy.requests_to("POST", "/api/v1/tasks");
    log.record(format!("task creations at the hub: {creates:?}"));
    assert_eq!(creates.len(), 2, "{creates:?}; {}", log.context());
    for request in &creates {
        assert_eq!(request.connection, pooled, "{creates:?}; {}", log.context());
        assert_eq!(
            request.auth_scheme.as_deref(),
            Some("ApiKey"),
            "{creates:?}"
        );
    }

    workstation.stop().await;
    proxy.cut().await;
    drop(exec_a);
    drop(exec_b);
    server.stop();
    log.record("passed");
    Ok(())
}

// =============================================================================
// test_attach_reaches_session_on_daemon_enrolled_executor
// =============================================================================

/// Accumulate a child's stdout on a thread (an attached client never closes
/// it by itself, so reading inline would hang the test rather than fail it).
fn drain(mut stdout: std::process::ChildStdout) -> Arc<std::sync::Mutex<Vec<u8>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = [0u8; 4096];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => sink.lock().expect("sink").extend_from_slice(&buf[..n]),
            }
        }
    });
    seen
}

fn text(seen: &Arc<std::sync::Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&seen.lock().expect("seen")).into_owned()
}

async fn wait_for_text(seen: &Arc<std::sync::Mutex<Vec<u8>>>, needle: &str) -> bool {
    let deadline = Instant::now() + PAINT_TIMEOUT;
    while Instant::now() < deadline {
        if text(seen).contains(needle) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// A tmux server on its own socket under its own `TMUX_TMPDIR`; killed on
/// drop. Nothing else is ever addressed.
struct TmuxServer {
    socket: String,
    tmpdir: PathBuf,
    initial_pane: String,
    pid: Option<libc::pid_t>,
}

impl TmuxServer {
    fn start(root: &Path, client: &CatalogClient, log: &mut TestLog) -> Result<Self> {
        let tmpdir = root.join("tmux");
        std::fs::create_dir_all(&tmpdir)?;
        let socket = format!(
            "ah-m14-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let mut command = ah_mux::tmux::new_tmux_command();
        // The panes run `ah` as the catalog client: its HOME, its catalog,
        // its log.
        command
            .env("HOME", &client.home)
            .env("AH_HOME", client.home.join(".ah"))
            .env("AH_LOG_FILE", log.process_log("tmux-panes"))
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_API_KEY")
            .env_remove("AH_SERVERS_CONFIG")
            .env_remove("XDG_CONFIG_HOME")
            .env("TMUX_TMPDIR", &tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", &socket, "-f", "/dev/null"])
            .args(["new-session", "-d", "-s", "main", "-x", "200", "-y", "60"])
            .stdin(Stdio::null());
        let output = command.output().context("start the private tmux server")?;
        ensure!(
            output.status.success(),
            "the private tmux server did not start: {}; {}",
            String::from_utf8_lossy(&output.stderr),
            log.context()
        );
        let mut server = Self {
            socket,
            tmpdir,
            initial_pane: String::new(),
            pid: None,
        };
        server.initial_pane = server.query("main:0", "#{pane_id}")?;
        server.pid = server.query("main:0", "#{pid}")?.parse().ok();
        Ok(server)
    }

    fn command(&self) -> Command {
        let mut command = ah_mux::tmux::new_tmux_command();
        command
            .env("TMUX_TMPDIR", &self.tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", &self.socket])
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.command().args(args).output().context("run tmux")?;
        ensure!(
            output.status.success(),
            "tmux {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn query(&self, target: &str, format: &str) -> Result<String> {
        Ok(self.run(&["display-message", "-p", "-t", target, format])?.trim().to_string())
    }

    /// What `ah` started in the initial pane sees (`$TMUX`, `$TMUX_PANE`).
    fn client_env(&self) -> Result<Vec<(String, String)>> {
        let socket_path = self.query("main:0", "#{socket_path}")?;
        let pid = self.query("main:0", "#{pid}")?;
        Ok(vec![
            ("TMUX".into(), format!("{socket_path},{pid},0")),
            ("TMUX_PANE".into(), self.initial_pane.clone()),
            (
                "TMUX_TMPDIR".into(),
                self.tmpdir.to_string_lossy().into_owned(),
            ),
        ])
    }

    /// The live panes marked as attached to `session_id`.
    fn panes_marked(&self, session_id: &str) -> Result<Vec<String>> {
        Ok(self
            .run(&[
                "list-panes",
                "-a",
                "-F",
                "#{pane_dead}\t#{pane_id}\t#{@ah_attach_session}",
            ])?
            .lines()
            .filter_map(|line| {
                let fields: Vec<&str> = line.splitn(3, '\t').collect();
                (fields.len() == 3 && fields[0] == "0" && fields[2] == session_id)
                    .then(|| fields[1].to_string())
            })
            .collect())
    }

    fn capture(&self, pane: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-J", "-S", "-", "-t", pane])
    }

    fn type_line(&self, pane: &str, text: &str) -> Result<()> {
        self.run(&["send-keys", "-t", pane, "-l", text])?;
        self.run(&["send-keys", "-t", pane, "Enter"])?;
        Ok(())
    }

    async fn wait_for_text(&self, pane: &str, needle: &str) -> bool {
        let deadline = Instant::now() + PAINT_TIMEOUT;
        while Instant::now() < deadline {
            if self.capture(pane).unwrap_or_default().contains(needle) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        false
    }
}

impl Drop for TmuxServer {
    fn drop(&mut self) {
        // Our own private server only (`-L <unique>` under our TMUX_TMPDIR).
        let killed = self.command().arg("kill-server").output().is_ok_and(|o| o.status.success());
        if !killed {
            if let Some(pid) = self.pid {
                // SAFETY: `kill` takes no pointers; `pid` is the server this
                // test started.
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
        }
    }
}

/// The one pane marked as attached to `session_id`, once it exists.
async fn the_marked_pane(tmux: &TmuxServer, session_id: &str, log: &TestLog) -> Result<String> {
    let deadline = Instant::now() + PAINT_TIMEOUT;
    loop {
        let marked = tmux.panes_marked(session_id)?;
        if marked.len() == 1 {
            return Ok(marked.into_iter().next().expect("one pane"));
        }
        ensure!(
            marked.len() < 2 && Instant::now() < deadline,
            "expected exactly one pane attached to {session_id}, found {marked:?}; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_attach_reaches_session_on_daemon_enrolled_executor() -> Result<()> {
    use std::io::Write as _;

    const MARKER: &str = "M14-ATTACH-IS-UP";
    // The session's program answers each line it reads; only the session can
    // print the answer, so seeing it proves the keys reached its PTY.
    const TYPED: &str = "m14-keys-through-the-hub";
    const ANSWER: &str = "pty-answered:m14-keys-through-the-hub";

    let mut log = TestLog::create(
        SUITE,
        "test_attach_reaches_session_on_daemon_enrolled_executor",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m14a")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    let executor = enroll(
        &hub,
        root,
        "m14-attach",
        // The terminal itself, not stdin: a non-interactive launch may hand
        // the agent its prompt on stdin, which then ends.
        &format!(
            "exec </dev/tty; echo {MARKER}; while read line; do echo \"pty-answered:$line\"; done"
        ),
        None,
        &mut log,
    )
    .await?;
    let proxy = RecordingProxy::start(&hub.rest_base());
    let client = CatalogClient::new(root, &proxy.url(), &hub.api_key, &mut log)?;
    let workspace = client.workspace.to_string_lossy().into_owned();

    // Two live sessions on the executor, placed through the catalog name.
    let place = |label: &str, log: &mut TestLog| {
        client.launch(
            &[
                "agent",
                "start",
                "--server",
                SERVER_NAME,
                "--executor",
                &executor.executor_id,
                "--agent",
                AGENT,
                "--non-interactive",
                "--prompt",
                "Self-Hosted-Fleet M14 attach probe",
                "--output-format",
                "json",
                "--cwd",
                &workspace,
            ],
            label,
            log,
        )
    };
    let first = place("agent-start-first", &mut log)?;
    let second = place("agent-start-second", &mut log)?;
    for session in [&first, &second] {
        assert_eq!(
            placed_executor(&hub.db_path, session).await?.as_deref(),
            Some(executor.executor_id.as_str()),
            "{}",
            log.context()
        );
        wait_for_status(&hub, session, |status| status == "running", &mut log).await?;
        // The executor's recorder listens where its attach stream looks.
        let socket = executor.socket_dir.join(format!("{session}.sock"));
        let deadline = Instant::now() + RUN_TIMEOUT;
        while !socket.exists() {
            ensure!(
                Instant::now() < deadline,
                "the executor never bound {}; {}",
                socket.display(),
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    // --- plain: ah session attach --server hub <first> ---------------------
    let mut attach = client
        .command(&mut log, "session-attach")
        .args(["session", "attach", "--server", SERVER_NAME, &first])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log.stdio()?)
        .spawn()
        .context("spawn ah session attach")?;
    let seen = drain(attach.stdout.take().context("attach stdout")?);
    let mut keys = attach.stdin.take().context("attach stdin")?;
    let painted = wait_for_text(&seen, MARKER).await;
    log.record(format!("attach painted={painted}: {:?}", text(&seen)));
    ensure!(
        painted,
        "the attach must repaint the session's terminal; {}",
        log.context()
    );
    keys.write_all(format!("{TYPED}\n").as_bytes())
        .context("type into the attach")?;
    keys.flush()?;
    let answered = wait_for_text(&seen, ANSWER).await;
    log.record(format!("typed line answered={answered}: {:?}", text(&seen)));
    ensure!(
        answered,
        "a line typed into the attach must reach the session's PTY and be answered; {}",
        log.context()
    );
    keys.write_all(b"\x02d").context("press the detach key")?;
    keys.flush()?;
    let deadline = Instant::now() + PAINT_TIMEOUT;
    let status = loop {
        if let Some(status) = attach.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = attach.kill();
            bail!("the attach did not detach; {}", log.context());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    log.record(format!("attach exited {status}: {:?}", text(&seen)));
    ensure!(status.success(), "the attach exits 0; {}", log.context());
    ensure!(
        text(&seen).contains(&format!("Detached from {first}")),
        "the attach says it detached; {}",
        log.context()
    );
    ensure!(
        hub_status(&hub.db_path, &first).await?.as_deref() == Some("running"),
        "detaching leaves the session running; {}",
        log.context()
    );

    // --- --split and --running, in a private tmux server -------------------
    let tmux = TmuxServer::start(root, &client, &mut log)?;
    let mux_env = tmux.client_env()?;
    let in_tmux = |args: &[&str], label: &str, log: &mut TestLog| -> Result<Outcome> {
        let output = client
            .command(log, label)
            .envs(mux_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .args(args)
            .output()
            .with_context(|| format!("run ah {args:?}"))?;
        let outcome = Outcome {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.record(format!(
            "ah {args:?} (in tmux): success={} stdout={} stderr={}",
            outcome.success, outcome.stdout, outcome.stderr
        ));
        Ok(outcome)
    };
    let split = in_tmux(
        &[
            "session",
            "attach",
            "--server",
            SERVER_NAME,
            "--split",
            "vertical",
            "--multiplexer",
            "tmux",
            "--",
            &first,
        ],
        "session-attach-split",
        &mut log,
    )?;
    ensure!(
        split.success,
        "attach --split: {}; {}",
        split.stderr,
        log.context()
    );
    let split_pane = the_marked_pane(&tmux, &first, &log).await?;
    ensure!(
        tmux.wait_for_text(&split_pane, MARKER).await,
        "the --split pane repaints the session: {:?}; {}",
        tmux.capture(&split_pane).unwrap_or_default(),
        log.context()
    );

    // `--running` opens a placement for the session that has none yet only.
    let running = in_tmux(
        &[
            "session",
            "attach",
            "--server",
            SERVER_NAME,
            "--running",
            "--split",
            "none",
            "--multiplexer",
            "tmux",
        ],
        "session-attach-running",
        &mut log,
    )?;
    ensure!(
        running.success,
        "attach --running: {}; {}",
        running.stderr,
        log.context()
    );
    let running_pane = the_marked_pane(&tmux, &second, &log).await?;
    ensure!(
        tmux.wait_for_text(&running_pane, MARKER).await,
        "the --running window repaints the second session: {:?}; {}",
        tmux.capture(&running_pane).unwrap_or_default(),
        log.context()
    );
    tmux.type_line(&running_pane, TYPED)?;
    ensure!(
        tmux.wait_for_text(&running_pane, ANSWER).await,
        "a line typed into the --running window is answered by the session: {:?}; {}",
        tmux.capture(&running_pane).unwrap_or_default(),
        log.context()
    );
    assert_eq!(
        tmux.panes_marked(&first)?.len(),
        1,
        "--running left the already placed session alone; {}",
        log.context()
    );

    // Server side: every attach was a terminal upgrade at the hub with the
    // catalog entry's API key, and the enrollment daemon served each one.
    for session in [&first, &second] {
        let upgrades = proxy.requests_to("GET", &format!("/api/v1/sessions/{session}/terminal"));
        log.record(format!("terminal upgrades for {session}: {upgrades:?}"));
        ensure!(!upgrades.is_empty(), "{upgrades:?}; {}", log.context());
        assert!(
            upgrades.iter().all(|request| request.auth_scheme.as_deref() == Some("ApiKey")),
            "{upgrades:?}; {}",
            log.context()
        );
    }
    let executor_log = std::fs::read_to_string(&executor.daemon_log).unwrap_or_default();
    for session in [&first, &second] {
        ensure!(
            executor_log
                .lines()
                .any(|line| line.contains("attach requested") && line.contains(session.as_str())),
            "the enrollment daemon served the attach of {session} (log {}); {}",
            executor.daemon_log.display(),
            log.context()
        );
    }
    let logged = std::fs::read_to_string(log.path()).unwrap_or_default();
    assert!(!logged.contains(&hub.api_key), "the key is never logged");

    drop(tmux);
    proxy.cut().await;
    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}

// =============================================================================
// test_executor_summary_counts_enrolled_single_user
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_executor_summary_counts_enrolled_single_user() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_executor_summary_counts_enrolled_single_user")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m14s")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;

    let before = hub.get_json("/api/v1/executors/summary").await?;
    log.record(format!("summary before enrollment: {before}"));
    let executor = enroll(&hub, root, "m14-summary", "exit 0", None, &mut log).await?;

    // The inventory lists it (the listing the badge must agree with) ...
    let listing = hub.get_json("/api/v1/executors").await?;
    let listed = listing["items"]
        .as_array()
        .context("items")?
        .iter()
        .filter(|item| item["id"] == executor.executor_id.as_str())
        .count();
    assert_eq!(listed, 1, "{listing}; {}", log.context());

    // ... and the summary counts it, available, under the OS it advertises.
    let summary = hub.get_json("/api/v1/executors/summary").await?;
    log.record(format!("summary after enrollment: {summary}"));
    let total_before = before["total"].as_u64().unwrap_or(0);
    let available_before = before["available"].as_u64().unwrap_or(0);
    assert_eq!(
        summary["total"].as_u64(),
        Some(total_before + 1),
        "the enrolled executor is counted: {summary}; {}",
        log.context()
    );
    assert_eq!(
        summary["available"].as_u64(),
        Some(available_before + 1),
        "and counted available: {summary}; {}",
        log.context()
    );
    let os = std::env::consts::OS;
    let os_before = before["byOs"][os]["total"].as_u64().unwrap_or(0);
    assert_eq!(
        summary["byOs"][os]["total"].as_u64(),
        Some(os_before + 1),
        "under the OS it advertises ({os}): {summary}; {}",
        log.context()
    );

    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}

// =============================================================================
// test_no_repo_task_gets_scratch_workspace
// =============================================================================

/// `POST /api/v1/tasks` at the hub for a task without a repository (the
/// WebUI's "No repository"), optionally placed on `executor`.
async fn create_no_repo_task(
    hub: &Hub,
    executor: Option<&str>,
    log: &mut TestLog,
) -> Result<(String, String)> {
    let mut labels = serde_json::Map::new();
    if let Some(executor) = executor {
        labels.insert("agentHarbor.executorId".into(), executor.into());
    }
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/tasks", hub.rest_base()))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .json(&serde_json::json!({
            "prompt": "Self-Hosted-Fleet M14 scratch workspace probe",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "agents": [{"type": AGENT, "version": "latest"}],
            "output": {"format": "text", "flavor": "native", "nonInteractive": true},
            "labels": labels,
        }))
        .send()
        .await
        .context("POST /api/v1/tasks")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "POST /api/v1/tasks (executor {executor:?}): {status} {body}"
    ));
    ensure!(
        status.is_success(),
        "the hub creates the task: {status} {body}; {}",
        log.context()
    );
    let response: serde_json::Value = serde_json::from_str(&body)?;
    let task_id = response["task_id"]
        .as_str()
        .or_else(|| response["taskId"].as_str())
        .context("task_id")?
        .to_string();
    Ok((task_id, session_id_of(&response, log)?))
}

/// The workspace path the hub records for `session_id`.
async fn recorded_workspace(db_path: &Path, session_id: &str) -> Result<Option<String>> {
    let pool = server_db(db_path).await?;
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT workspace_path FROM sessions WHERE id = ?")
            .bind(session_id)
            .fetch_optional(&pool)
            .await
            .context("query the session's workspace")?;
    pool.close().await;
    Ok(row.and_then(|row| row.0))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_no_repo_task_gets_scratch_workspace() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_no_repo_task_gets_scratch_workspace")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();

    // The hub runs its own sessions with a stand-in agent on its PATH and
    // keeps their scratch workspaces under a root of the test's.
    let hub_bin = root.join("hub-bin");
    std::fs::create_dir_all(&hub_bin)?;
    let hub_marker = root.join("hub.ran");
    ah_test_process_tree::write_executable(
        hub_bin.join(AGENT),
        stand_in_agent("hub", &hub_marker, "exit 0"),
    )?;
    let hub_scratch = root.join("hub-scratch");
    let hub = Hub::new(root.join("hub-home"), "hub-m14w")?;
    let mut server = hub
        .start_with_env(
            &[],
            &[],
            &[
                ("PATH", path_with(&hub_bin)),
                // The launcher prefers an installed agent over `PATH`; the
                // stand-in is named explicitly so no real agent ever runs.
                ("AH_CLAUDE_BINARY", hub_bin.join(AGENT).into_os_string()),
                (
                    "AH_SCRATCH_WORKSPACES_DIR",
                    hub_scratch.clone().into_os_string(),
                ),
                // The hub's own launch (`ah claude`) refuses to start a
                // non-interactive Claude session with no credential; the
                // stand-in never presents it to anyone.
                (
                    "ANTHROPIC_API_KEY",
                    OsString::from("sk-ant-m14-stand-in-agent"),
                ),
            ],
            &mut log,
            "hub start",
        )
        .await?;

    // --- run by the hub itself ---------------------------------------------
    let (task_id, session_id) = create_no_repo_task(&hub, None, &mut log).await?;
    let expected = std::fs::canonicalize(&hub_scratch)
        .unwrap_or(hub_scratch.clone())
        .join(&task_id);
    let deadline = Instant::now() + RUN_TIMEOUT;
    while runs(&hub_marker).is_empty() {
        let status = hub_status(&hub.db_path, &session_id).await?;
        if matches!(status.as_deref(), Some("failed" | "cancelled" | "stopped")) {
            // Why, from the hub's own record of the session.
            let logs = hub
                .get_json(&format!("/api/v1/sessions/{session_id}/logs"))
                .await
                .map(|logs| logs.to_string())
                .unwrap_or_else(|error| format!("{error:#}"));
            log.record(format!("the hub's logs of {session_id}: {logs}"));
        }
        ensure!(
            Instant::now() < deadline
                && !matches!(status.as_deref(), Some("failed" | "cancelled" | "stopped")),
            "the hub never ran the session (status {status:?}); {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let ran = runs(&hub_marker);
    log.record(format!("hub run: {ran:?}"));
    assert!(
        expected.is_dir(),
        "the scratch workspace exists; {}",
        log.context()
    );
    assert_eq!(
        PathBuf::from(&ran[0].2),
        expected,
        "the hub's session started in its task's scratch workspace; {}",
        log.context()
    );
    let recorded = recorded_workspace(&hub.db_path, &session_id).await?;
    log.record(format!("recorded workspace: {recorded:?}"));
    assert_eq!(
        recorded
            .as_deref()
            .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))),
        Some(expected.clone()),
        "the hub records it as the session's workspace; {}",
        log.context()
    );

    // --- placed on an enrolled executor ------------------------------------
    let executor = enroll(&hub, root, "m14-scratch", "exit 0", None, &mut log).await?;
    let (_, placed_session) =
        create_no_repo_task(&hub, Some(&executor.executor_id), &mut log).await?;
    assert_eq!(
        placed_executor(&hub.db_path, &placed_session).await?.as_deref(),
        Some(executor.executor_id.as_str()),
        "{}",
        log.context()
    );
    wait_for_runs(&executor, 1, &log).await?;
    let ran = runs(&executor.marker);
    log.record(format!("executor run: {ran:?}"));
    let expected = std::fs::canonicalize(&executor.scratch_root)
        .unwrap_or(executor.scratch_root.clone())
        .join(&placed_session);
    assert!(
        expected.is_dir(),
        "the executor's scratch workspace exists; {}",
        log.context()
    );
    assert_eq!(
        PathBuf::from(&ran[0].2),
        expected,
        "the placed session started in a scratch workspace on its executor; {}",
        log.context()
    );
    wait_for_status(
        &hub,
        &placed_session,
        |status| status == "completed",
        &mut log,
    )
    .await?;

    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}
