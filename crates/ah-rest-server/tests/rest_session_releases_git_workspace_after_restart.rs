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
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/REST-Service/API.md

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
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
        extras: None,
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
        allowed_tools: None,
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
    async fn start(config: &ServerConfig) -> anyhow::Result<Self> {
        let deps = DefaultServerDependencies::new(config.clone()).await?;
        let (state, executor) = deps.into_state_with_abort_handles();
        let server = Server::with_state(state.config.clone(), state).await?;
        let bound = server.bind().await?;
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
