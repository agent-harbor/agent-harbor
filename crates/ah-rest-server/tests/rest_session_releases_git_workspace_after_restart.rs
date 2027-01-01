// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's provisioned Git worktree is released by a stop or a cancel
//! that arrives after the server restarted
//! (`specs/REST-Service/API.md`, "Stop / Cancel";
//! issue `2026-10-31-the-rest-executor-forgets-the-git-workspaces-it-provisioned-when-the-daemon-restarts`).
//!
//! The path driven is the production one: `POST /api/v1/tasks` with the
//! `git_worktree` working-copy mode in a scratch repository, the real executor
//! provisioning the worktree through `ah branch create`, a stand-in agent
//! (`mock-agent` with a one-line scenario) that exits at once, the session
//! reaching `completed` with its worktree kept for inspection, then — after
//! the server was stopped and a new one started over the same database —
//! `POST /api/v1/sessions/{id}/stop` or `DELETE /api/v1/sessions/{id}`,
//! which runs `ah agent workspace cleanup`. A control case releases without
//! the restart.
//!
//! Everything runs under scratch roots (`HOME`, `AH_HOME`, `AH_CACHE_HOME`,
//! `XDG_CACHE_HOME`, the sockets), so no worktree is ever registered outside
//! the scratch repository and nothing of the operator's is touched.
//!
//! The same file also holds the regression guard for Agent Session Supervision
//! section 3.1, rule 7 (`test_session_supervision_rest_workspace_obligation_*`
//! below): the obligation a REST launch commits before it provisions its
//! workspace lives in the REST server's own ledger, which is not the daemon's
//! default database, and the real `ah branch create --branch-id` allocator must
//! find it there. The negative cases run that same real allocator against
//! ledgers seeded with real SQLite rows.
//!
//! Nothing of `ah`, Git, the server or the ledger is mocked: the stand-in agent
//! is the real `mock-agent` executable replaying a scenario, because the
//! subject is the workspace allocation and not a vendor agent.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/REST-Service/API.md
//! @spec specs/Agent-Session-Supervision.md

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use tokio::task::JoinHandle;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// Which lifecycle action releases the workspace.
#[derive(Clone, Copy, Debug)]
enum Release {
    /// `POST /api/v1/sessions/{id}/stop`.
    Stop,
    /// `DELETE /api/v1/sessions/{id}`.
    Cancel,
}

/// The scratch roots every process of the test — the server, `ah`, the
/// stand-in agent — runs under.
struct Scratch {
    root: tempfile::TempDir,
}

impl Scratch {
    fn new() -> anyhow::Result<Self> {
        let root = tempfile::tempdir()?;
        for dir in ["home", "cache", "sockets", "ah-home", "recordings"] {
            std::fs::create_dir_all(root.path().join(dir))?;
        }
        Ok(Self { root })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// The environment the server's own subprocesses (`ah branch create`,
    /// `ah agent workspace cleanup`, the agent launch) run with. The Git
    /// provider keeps worktrees under `AH_CACHE_HOME`, and the cleanup
    /// resolves them from the same root.
    fn env(&self, ah: &Path) -> Vec<(String, String)> {
        let s = |path: PathBuf| path.to_string_lossy().into_owned();
        vec![
            ("HOME".into(), s(self.path("home"))),
            ("_AH_TEST_HOME".into(), s(self.path("home"))),
            ("AH_HOME".into(), s(self.path("ah-home"))),
            ("AH_CACHE_HOME".into(), s(self.path("cache"))),
            ("XDG_CACHE_HOME".into(), s(self.path("cache"))),
            ("AH_SOCKET_DIR".into(), s(self.path("sockets"))),
            (
                "AH_DAEMON_PID_FILE".into(),
                s(self.path("ah-home").join("server.pid")),
            ),
            (
                "AH_DAEMON_CONTROL_SOCK".into(),
                s(self.path("sockets").join("daemon.sock")),
            ),
            (
                "AH_DAEMON_DB_PATH".into(),
                s(self.path("ah-home").join("daemon.sqlite")),
            ),
            (
                "AH_LOG_FILE".into(),
                s(self.path("ah-home").join("agent-harbor.log")),
            ),
            ("AH_BIN".into(), ah.to_string_lossy().into_owned()),
        ]
    }
}

/// Put the scratch roots in this process's environment too: the executor
/// resolves its socket directory from it, and a test must never reach the
/// operator's cache, home or tmux server.
fn isolate_process_env(env: &[(String, String)]) {
    for (name, value) in env {
        // SAFETY: the test is `serial(env)`; no other test touches the
        // environment while it runs.
        unsafe { std::env::set_var(name, value) };
    }
    for name in ["TMUX", "AH_SESSION_ID", "AH_AGENT_LAUNCHED_BY"] {
        // SAFETY: as above.
        unsafe { std::env::remove_var(name) };
    }
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=wtleak",
            "-c",
            "user.email=wtleak@example.test",
        ])
        .args(args)
        .current_dir(dir)
        .reliable_output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A scratch repository with one commit on `main`.
fn scratch_repository(root: &Path) -> anyhow::Result<PathBuf> {
    let repo = root.join("source");
    std::fs::create_dir_all(&repo)?;
    git(&repo, &["init", "--quiet"])?;
    git(&repo, &["checkout", "-b", "main"])?;
    git(&repo, &["config", "commit.gpgsign", "false"])?;
    std::fs::write(repo.join("README.md"), "# scratch\n")?;
    git(&repo, &["add", "README.md"])?;
    git(&repo, &["commit", "--quiet", "-m", "initial"])?;
    Ok(repo)
}

/// The Git worktrees the scratch cache holds, and how many worktrees the
/// repository registers (its main one counts).
fn git_worktree_footprint(cache: &Path, repo: &Path) -> anyhow::Result<(Vec<PathBuf>, usize)> {
    let left = std::fs::read_dir(cache.join("ah").join("git-worktrees"))
        .map(|entries| entries.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect())
        .unwrap_or_default();
    let registered = git(repo, &["worktree", "list", "--porcelain"])?
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    Ok((left, registered))
}

/// The stand-in agent: `mock-agent`, built beside `ah`, replaying a scenario
/// of one assistant message, after which it exits.
fn stand_in_agent(ah: &Path, scratch: &Scratch) -> anyhow::Result<AcpLaunchCommand> {
    let mock_agent = ah.with_file_name("mock-agent");
    anyhow::ensure!(
        mock_agent.is_file(),
        "the stand-in agent must be built beside ah (cargo build -p mock-agent --bin mock-agent): {}",
        mock_agent.display()
    );
    let scenario = scratch.path("exit-at-once.yaml");
    std::fs::write(
        &scenario,
        "name: exit_at_once\n\
         initialPrompt: release the workspace after a restart\n\
         repo:\n  init: true\n\
         timeline:\n\
         \x20 - llmResponse:\n\
         \x20     - assistant:\n\
         \x20         - content: done\n\
         \x20           relativeTime: 0\n",
    )?;
    Ok(AcpLaunchCommand {
        binary: mock_agent,
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario.to_string_lossy().into_owned(),
        ],
    })
}

fn task_request(repo: &Path, agent: AcpLaunchCommand) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "release the workspace after a restart".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(repo.to_string_lossy().into_owned()),
        working_copy_mode: Some("git_worktree".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "test".to_string(),
            },
            // No model: `mock-agent` implements no `session/set_model`, and a
            // model the launch names explicitly is a fatal rejection
            // (issue `2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup`).
            model: String::new(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("stand-in".to_string()),
            acp_stdio_launch_command: Some(agent),
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A server with its executor, over `config.database_path`.
struct RunningServer {
    base_url: String,
    shutdown: tokio::sync::oneshot::Sender<()>,
    handle: JoinHandle<()>,
    executor: Vec<tokio::task::AbortHandle>,
}

impl RunningServer {
    /// Start a server over `config`, with a session listener of its own as
    /// the daemon binds one (`ah daemon`, `BoundServer::with_session_listener`).
    /// A REST task that names no sandbox runs its agent under the launcher's
    /// default profile, `local` (`specs/CLI/sandbox.md` § Sandbox Profile
    /// Selection and Shared Flags), and a sandboxed session holding a
    /// capability token reaches the daemon only through that listener, so a
    /// server without one cannot run it.
    async fn start(config: &ServerConfig) -> anyhow::Result<Self> {
        let session_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut config = config.clone();
        config.session_listener_addr = Some(session_listener.local_addr()?);
        let deps = DefaultServerDependencies::new(config).await?;
        let (state, executor) = deps.into_state_with_abort_handles();
        let server = Server::with_state(state.config.clone(), state).await?;
        let bound = server.bind().await?.with_session_listener(session_listener);
        let base_url = format!("http://{}", bound.local_addr());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            bound
                .serve_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("server should run");
        });
        wait_for_health(&base_url).await?;
        Ok(Self {
            base_url,
            shutdown,
            handle,
            executor,
        })
    }

    fn client(&self) -> anyhow::Result<RestClient> {
        Ok(RestClient::from_url(&self.base_url, AuthConfig::default())?)
    }

    /// Stop the server as a process exit would: its executor's loop ends
    /// with it, and nothing of its memory reaches the next server.
    async fn stop(self) {
        for executor in self.executor {
            executor.abort();
        }
        let _ = self.shutdown.send(());
        let _ = self.handle.await;
    }
}

async fn wait_for_health(base_url: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return Ok(());
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Wait until the session reaches a terminal status.
async fn wait_for_terminal(client: &RestClient, session_id: &str) -> anyhow::Result<SessionStatus> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    loop {
        let session = client.get_session(session_id).await?;
        if session.status.is_terminal() {
            return Ok(session.status);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "session {session_id} did not end: {:?}",
            session.status
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Run a session to completion in a Git worktree, restart the server when
/// `restart`, release the session with `release`, and assert the worktree is
/// gone from the cache and from the repository's registrations.
async fn git_workspace_is_released(
    test_name: &str,
    release: Release,
    restart: bool,
) -> anyhow::Result<()> {
    let mut log = FailureLog::new(
        "rest_session_releases_git_workspace_after_restart",
        test_name,
    );
    let scratch = Scratch::new()?;
    let ah = PathBuf::from(
        ah_core::agent_executor::ah_full_path().map_err(|error| anyhow::anyhow!(error))?,
    );
    let env = scratch.env(&ah);
    isolate_process_env(&env);
    let repo = scratch_repository(scratch.root.path())?;
    let cache = scratch.path("cache");

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: scratch.path("rest.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(scratch.path("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    config.execution.agent_env_overrides = env;

    let server = RunningServer::start(&config).await?;
    let client = server.client()?;
    let task = client.create_task(&task_request(&repo, stand_in_agent(&ah, &scratch)?)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    log.record(format_args!("task {} session {session_id}", task.task_id));

    let ended = wait_for_terminal(&client, &session_id).await?;
    let session = client.get_session(&session_id).await?;
    log.record(format_args!("ended {ended:?}: {session:?}"));
    anyhow::ensure!(
        ended == SessionStatus::Completed,
        "the stand-in agent's session completes: {ended:?}"
    );
    let (left, registered) = git_worktree_footprint(&cache, &repo)?;
    log.record(format_args!(
        "after completion: left={left:?} registered_worktrees={registered}"
    ));
    anyhow::ensure!(
        left.len() == 1 && registered == 2,
        "a completed session keeps its worktree until a stop or cancel: left={left:?} registered_worktrees={registered}"
    );

    let (server, client) = if restart {
        server.stop().await;
        log.record(format_args!(
            "server restarted over {}",
            config.database_path
        ));
        let server = RunningServer::start(&config).await?;
        let client = server.client()?;
        (server, client)
    } else {
        (server, client)
    };
    let after_restart = client.get_session(&session_id).await?;
    log.record(format_args!("before release: {after_restart:?}"));
    match release {
        Release::Stop => client.stop_session(&session_id, None).await?,
        Release::Cancel => client.cancel_session(&session_id).await?,
    }

    let (left, registered) = git_worktree_footprint(&cache, &repo)?;
    log.record(format_args!(
        "after {release:?}: left={left:?} registered_worktrees={registered}"
    ));
    server.stop().await;
    assert!(
        left.is_empty() && registered == 1,
        "a {release:?} {} must release the session's Git worktree: left={left:?} registered_worktrees={registered}",
        if restart {
            "after the server restarted"
        } else {
            "by the server that provisioned it"
        }
    );
    Ok(())
}

/// `POST /api/v1/sessions/{id}/stop` after a restart releases the worktree
/// the previous server provisioned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn rest_session_releases_its_git_workspace_on_stop_after_a_restart() -> anyhow::Result<()> {
    git_workspace_is_released(
        "rest_session_releases_its_git_workspace_on_stop_after_a_restart",
        Release::Stop,
        true,
    )
    .await
}

/// `DELETE /api/v1/sessions/{id}` after a restart releases it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn rest_session_releases_its_git_workspace_on_cancel_after_a_restart() -> anyhow::Result<()> {
    git_workspace_is_released(
        "rest_session_releases_its_git_workspace_on_cancel_after_a_restart",
        Release::Cancel,
        true,
    )
    .await
}

/// The control case: the server that provisioned the worktree releases it on
/// stop, which pins the restart as the cause of the leak above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn rest_session_releases_its_git_workspace_on_stop_without_a_restart() -> anyhow::Result<()> {
    git_workspace_is_released(
        "rest_session_releases_its_git_workspace_on_stop_without_a_restart",
        Release::Stop,
        false,
    )
    .await
}

/// A session of `POST /api/v1/sessions` over ACP that asks for no sandbox restriction
/// starts its agent, which leaves a file in the workspace, and ends. The refusals:
/// `acp_session_sandbox_refusals.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn a_session_over_acp_without_a_sandbox_restriction_starts_its_agent() -> anyhow::Result<()> {
    let mut log = FailureLog::new(
        "rest_session_releases_git_workspace_after_restart",
        "a_session_over_acp_without_a_sandbox_restriction_starts_its_agent",
    );
    let scratch = Scratch::new()?;
    let ah = PathBuf::from(
        ah_core::agent_executor::ah_full_path().map_err(|error| anyhow::anyhow!(error))?,
    );
    let env = scratch.env(&ah);
    isolate_process_env(&env);
    let repo = scratch_repository(scratch.root.path())?;
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: scratch.path("rest.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(scratch.path("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    config.execution.agent_env_overrides = env;

    // The stand-in agent behind a script that first leaves the file.
    let mut command = stand_in_agent(&ah, &scratch)?;
    let started = repo.join("agent-started");
    let script = scratch.path("agent.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n: > '{}'\nexec '{}' \"$@\"\n",
            started.display(),
            command.binary.display()
        ),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    command.binary = script;
    let agent = task_request(&repo, command).agents.remove(0);
    let server = RunningServer::start(&config).await?;
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/sessions", server.base_url))
        .json(&serde_json::json!({
            "prompt": "release the workspace after a restart",
            "workspace_path": repo,
            "agent": agent,
            "sandbox": { "mode": "dynamic" },
            // One turn, after which the agent ends.
            "output": { "format": "text", "flavor": "native", "nonInteractive": true },
        }))
        .send()
        .await?;
    let (status, created) = (response.status(), response.text().await?);
    log.record(format_args!("created: {status} {created}"));
    anyhow::ensure!(status.is_success(), "{status} {created}");
    let created: serde_json::Value = serde_json::from_str(&created)?;
    let session_id = created["session_id"].as_str().expect("session id");
    let client = server.client()?;
    let ended = wait_for_terminal(&client, session_id).await?;
    let session = client.get_session(session_id).await?;
    log.record(format_args!("ended {ended:?}: {session:?}"));
    server.stop().await;
    anyhow::ensure!(started.is_file(), "the agent did not start: {ended:?}");
    // The end of a supervised launch may be recorded as either.
    anyhow::ensure!(
        matches!(ended, SessionStatus::Completed | SessionStatus::Interrupted),
        "the session ends: {ended:?}"
    );
    Ok(())
}

/// `ah branch create --branch-id <id>` as a launch's allocator runs it, in a
/// fresh scratch repository, under the scratch roots, with the reservation
/// ledger the launcher names (`None`: the launcher named none).
fn real_allocator(
    ah: &Path,
    scratch: &Scratch,
    repo: &Path,
    branch_id: &str,
    reservation_ledger: Option<&Path>,
) -> anyhow::Result<std::process::Output> {
    let mut command = Command::new(ah);
    command
        .envs(scratch.env(ah))
        .env("AH_BRANCH_EPHEMERAL_OWNER", "1")
        .env_remove(ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV);
    if let Some(ledger) = reservation_ledger {
        command.env(ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV, ledger);
    }
    Ok(command
        .args(["branch", "create", "--json", "--working-copy", "worktree"])
        .args(["--fs-snapshots", "git", "--branch-id", branch_id])
        .arg("--cwd")
        .arg(repo)
        .current_dir(repo)
        .reliable_output()?)
}

/// Commit a managed obligation that names `branch_id` to the SQLite ledger at
/// `path` with a real insert, the way the launch's write-ahead step leaves it.
/// `open` false leaves it terminal (a closed obligation).
async fn commit_obligation_naming(
    path: &Path,
    session_id: &str,
    branch_id: &str,
    open: bool,
) -> anyhow::Result<()> {
    let db =
        ah_local_db::Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default()).await?;
    let (desired, evidence) = if open {
        ("progressing", "NULL")
    } else {
        ("terminal", "'completed'")
    };
    sqlx::query(&format!(
        "INSERT INTO session_obligations (obligation_id, org_id, session_id, branch_id, owner_id, \
         launch_surface_id, desired_progress, terminal_evidence_kind, observed_execution, \
         launch_capsule_revision, launch_capsule_json, activation_payload_identity, \
         payload_release_authority, start_effect_root_id, admitted_at, updated_at, last_event_id) \
         VALUES ('ob-{session_id}', '{org}', '{session_id}', '{branch_id}', '{branch_id}', \
         'rest-task', '{desired}', {evidence}, 'absent', 'rev', '{{}}', '[]', 'authority', 'root', \
         '2026-11-15T00:00:00.000Z', '2026-11-15T00:00:00.000Z', 'event')",
        org = ah_local_db::DEFAULT_TENANT_ID
    ))
    .execute(db.pool())
    .await?;
    db.close().await;
    Ok(())
}

/// A REST server whose ledger is not the daemon's default database launches a
/// `git_worktree` session: the obligation it commits before provisioning is
/// found by the real `ah branch create --branch-id` allocator, so the session
/// reaches its stand-in agent. The obligation is in the server's ledger and
/// not in the daemon's, which is what would make the allocator refuse it if it
/// looked in the wrong one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_workspace_obligation_is_found_by_the_real_allocator()
-> anyhow::Result<()> {
    let mut log = FailureLog::new(
        "rest_session_releases_git_workspace_after_restart",
        "test_session_supervision_rest_workspace_obligation_is_found_by_the_real_allocator",
    );
    let scratch = Scratch::new()?;
    let ah = PathBuf::from(
        ah_core::agent_executor::ah_full_path().map_err(|error| anyhow::anyhow!(error))?,
    );
    let env = scratch.env(&ah);
    isolate_process_env(&env);
    let repo = scratch_repository(scratch.root.path())?;
    let rest_ledger = scratch.path("rest.sqlite");
    let daemon_ledger = scratch.path("ah-home").join("daemon.sqlite");
    anyhow::ensure!(
        rest_ledger != daemon_ledger,
        "the two ledgers are different files"
    );

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: rest_ledger.to_string_lossy().into_owned(),
        recordings_dir: Some(scratch.path("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    config.execution.agent_env_overrides = env;

    let server = RunningServer::start(&config).await?;
    let client = server.client()?;
    let task = client.create_task(&task_request(&repo, stand_in_agent(&ah, &scratch)?)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    let ended = wait_for_terminal(&client, &session_id).await?;
    let session = client.get_session(&session_id).await?;
    log.record(format_args!(
        "session {session_id} ended {ended:?}: {session:?}"
    ));
    server.stop().await;
    anyhow::ensure!(
        ended == SessionStatus::Completed,
        "the allocator accepts the branch the launch reserved and the session reaches its agent: {ended:?}"
    );

    // Where the reservation lives: the server's ledger names the branch (the
    // session's obligation), the daemon's default database does not.
    let branch_id = ah_session_supervision::workspace_branch_id(&session_id);
    let rest_pool = ah_local_db::connection::open_sqlite_read_only(&rest_ledger).await?;
    let in_rest: bool = sqlx::query(
        "SELECT 1 FROM session_obligations WHERE branch_id = ? AND management_mode = 'managed'",
    )
    .bind(&branch_id)
    .fetch_optional(&rest_pool)
    .await?
    .is_some();
    anyhow::ensure!(
        in_rest,
        "the REST server's ledger holds the obligation naming {branch_id}"
    );
    if daemon_ledger.is_file() {
        let daemon_pool = ah_local_db::connection::open_sqlite_read_only(&daemon_ledger).await?;
        let in_daemon: bool = sqlx::query("SELECT 1 FROM session_obligations WHERE branch_id = ?")
            .bind(&branch_id)
            .fetch_optional(&daemon_pool)
            .await?
            .is_some();
        anyhow::ensure!(
            !in_daemon,
            "the daemon's default database does not hold {branch_id}"
        );
    }
    Ok(())
}

/// The guard stays meaningful when the launcher names its ledger: an id no
/// open obligation names is refused, another session's open id is refused when
/// the caller cannot point at the ledger that names it, and a closed
/// obligation does not count. Nothing is allocated for a refusal. The same
/// real allocator accepts the id an open obligation of the named ledger names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_session_supervision_rest_workspace_obligation_guard_still_refuses_unreserved_ids()
-> anyhow::Result<()> {
    let mut log = FailureLog::new(
        "rest_session_releases_git_workspace_after_restart",
        "test_session_supervision_rest_workspace_obligation_guard_still_refuses_unreserved_ids",
    );
    let scratch = Scratch::new()?;
    let ah = PathBuf::from(
        ah_core::agent_executor::ah_full_path().map_err(|error| anyhow::anyhow!(error))?,
    );
    isolate_process_env(&scratch.env(&ah));
    let repo = scratch_repository(scratch.root.path())?;
    let ledger = scratch.path("rest.sqlite");
    let other_ledger = scratch.path("another-server.sqlite");

    let open_id = "branch-123e4567-e89b-12d3-a456-426614174001";
    let closed_id = "branch-123e4567-e89b-12d3-a456-426614174002";
    let unnamed_id = "branch-123e4567-e89b-12d3-a456-426614174003";
    commit_obligation_naming(&ledger, "session-open", open_id, true).await?;
    commit_obligation_naming(&ledger, "session-closed", closed_id, false).await?;
    // Another server's ledger, with a different session's obligation.
    commit_obligation_naming(&other_ledger, "session-elsewhere", unnamed_id, true).await?;

    let mut refused = |id: &str, named: Option<&Path>| -> anyhow::Result<String> {
        let output = real_allocator(&ah, &scratch, &repo, id, named)?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        log.record(format_args!(
            "{id} ledger={named:?}: {:?} {stderr}",
            output.status
        ));
        anyhow::ensure!(
            !output.status.success(),
            "`--branch-id {id}` must be refused with ledger {named:?}: {stderr}"
        );
        anyhow::ensure!(
            stderr.contains("not named by an open session obligation"),
            "the refusal names its reason: {stderr}"
        );
        Ok(stderr)
    };
    let worktrees = || git_worktree_footprint(&scratch.path("cache"), &repo);

    // An id no obligation of the named ledger names.
    refused(unnamed_id, Some(&ledger))?;
    // Another session's open id, from a caller that names a different ledger
    // (the other server's) or none (so the daemon's default database, which is
    // not the REST server's), cannot take over the branch.
    refused(open_id, Some(&other_ledger))?;
    refused(open_id, None)?;
    // A closed obligation no longer protects or reserves its branch.
    refused(closed_id, Some(&ledger))?;
    // A named ledger file that does not exist is refused, and not created.
    let missing = scratch.path("missing.sqlite");
    let output = real_allocator(&ah, &scratch, &repo, open_id, Some(&missing))?;
    anyhow::ensure!(
        !output.status.success() && !missing.exists(),
        "a missing ledger is refused, not created"
    );
    let (left, registered) = worktrees()?;
    anyhow::ensure!(
        left.is_empty() && registered == 1,
        "nothing is allocated for a refused id: left={left:?} registered_worktrees={registered}"
    );

    // The id an open obligation of the named ledger names is accepted.
    let accepted = real_allocator(&ah, &scratch, &repo, open_id, Some(&ledger))?;
    log.record(format_args!("accepted: {accepted:?}"));
    anyhow::ensure!(
        accepted.status.success(),
        "the reserved id is created: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&accepted.stdout)?;
    anyhow::ensure!(
        json["branch_id"] == open_id,
        "the allocator used the id it was handed: {json}"
    );
    Ok(())
}
