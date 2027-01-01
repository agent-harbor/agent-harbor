// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every way a server starts a session that asks for the AgentHarborFS
//! interpose provider ends in the refusal of `ah branch create --for-launch`
//! (`specs/CLI/snapshot.md` § `ah branch`, "Working copies of launches"): a
//! task, an occurrence of a scheduled task, and a fork of a session. The
//! refusal comes before a branch is made or an agent starts, and the session's
//! own events carry its sentence. The launches of the command line are in
//! `crates/ah-cli/tests/interpose_launch_refusal.rs`.
//!
//! Nothing is mocked: the server, its executor, its scheduler and the ledger
//! are real, and `AH_BIN` names a script that runs the real `ah` and keeps a
//! copy of what `ah branch create` was told and said. No snapshots daemon is
//! reachable, so a launch that is not refused fails with another message
//! instead of reaching one of the host.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{DEFAULT_TENANT_ID, ScheduledTasksStore};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionBranchRequest, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const REFUSED: &str = "refusing to launch: the provider `agentharborfs-interpose` was named, and a launch cannot \
     bind its program";

/// A server with its executor and scheduler, and the scratch roots every
/// process it starts runs under.
struct World {
    root: tempfile::TempDir,
    base_url: String,
    client: RestClient,
    pool: sqlx::AnyPool,
    tasks: Vec<tokio::task::AbortHandle>,
    log: FailureLog,
}

impl Drop for World {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl World {
    async fn start(test: &str) -> anyhow::Result<Self> {
        let log = FailureLog::new("interpose_launch_ways_in", test);
        let root = tempfile::tempdir()?;
        let path = |name: &str| root.path().join(name);
        for dir in ["home", "cache", "sockets", "ah-home", "recordings", "repo"] {
            std::fs::create_dir_all(path(dir))?;
        }
        init_repository(&path("repo"))?;
        let ah = ah_core::agent_executor::ah_full_path().map_err(|error| anyhow::anyhow!(error))?;
        let recorder = path("ah");
        ah_test_process_tree::write_executable(
            &recorder,
            recorder_script(Path::new(&ah), root.path()),
        )?;

        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        let env: Vec<(String, String)> = [
            ("HOME", path("home")),
            ("_AH_TEST_HOME", path("home")),
            ("AH_HOME", path("ah-home")),
            ("AH_CACHE_HOME", path("cache")),
            ("XDG_CACHE_HOME", path("cache")),
            ("AH_SOCKET_DIR", path("sockets")),
            ("AH_DAEMON_PID_FILE", path("ah-home/server.pid")),
            ("AH_DAEMON_CONTROL_SOCK", path("sockets/daemon.sock")),
            ("AH_DAEMON_DB_PATH", path("ah-home/daemon.sqlite")),
            ("AH_LOG_FILE", path("ah-home/agent-harbor.log")),
            ("AH_FS_SNAPSHOTS_DAEMON_SOCKET", path("sockets/none.sock")),
            ("AH_BIN", recorder),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), text(value)))
        .collect();
        // The executor resolves its sockets and `ah` from this process's
        // environment as well.
        for (name, value) in &env {
            // SAFETY: every test here is `serial(env)`.
            unsafe { std::env::set_var(name, value) };
        }
        for name in [
            "TMUX",
            "AH_SESSION_ID",
            "AH_AGENT_LAUNCHED_BY",
            "AH_FS_SNAPSHOTS",
            "AH_EXECUTION_ENVIRONMENT",
            "AH_REMOTE_SERVER",
            "AH_REST_BASE_URL",
            "AH_BRANCH_PRE_CREATE",
            "AH_BRANCH_POST_CREATE",
            "AH_BRANCH_ID",
            "AH_BRANCH_PATH",
            "AH_BRANCH_EXEC_PATH",
            "AH_BRANCH_EXEC_INODE",
            "AH_BRANCH_BINDING",
            "AGENTHARBORFS_INTERPOSE_SOCKET",
            "AGENTHARBORFS_BRANCH_ID",
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            "AGENTHARBORFS_INTERPOSE_BRANCH_VIEW",
            "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR",
        ] {
            // SAFETY: as above.
            unsafe { std::env::remove_var(name) };
        }

        let session_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            database_path: text(path("rest.sqlite")),
            recordings_dir: Some(path("recordings")),
            session_listener_addr: Some(session_listener.local_addr()?),
            ..ServerConfig::default()
        };
        config.execution.agent_env_overrides = env;
        let deps = DefaultServerDependencies::new(config).await?;
        let (state, mut tasks) = deps.into_state_with_abort_handles();
        let pool = state.db.pool().clone();
        let server = Server::with_state(state.config.clone(), state).await?;
        let bound = server.bind().await?.with_session_listener(session_listener);
        let base_url = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        tasks.push(serving.abort_handle());
        let client = RestClient::from_url(&base_url, AuthConfig::default())?;
        let world = Self {
            root,
            base_url,
            client,
            pool,
            tasks,
            log,
        };
        world.wait_until_healthy().await?;
        Ok(world)
    }

    async fn wait_until_healthy(&self) -> anyhow::Result<()> {
        let healthz = format!("{}/api/v1/healthz", self.base_url);
        let http = reqwest::Client::new();
        for _ in 0..600 {
            if let Ok(response) = http.get(&healthz).send().await {
                if response.status().is_success() {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::bail!("the server did not become healthy at {healthz}")
    }

    /// A task in the scratch repository that names the interpose provider. Its
    /// agent would leave the file `agent-ran`.
    fn task(&self) -> CreateTaskRequest {
        let ran = self.root.path().join("agent-ran");
        CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "write one file".to_string(),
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
            workspace_path: Some(self.root.path().join("repo").to_string_lossy().into_owned()),
            working_copy_mode: Some("overlay_interpose".to_string()),
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Acp,
                    version: "test".to_string(),
                },
                model: String::new(),
                count: 1,
                settings: HashMap::new(),
                display_name: Some("stand-in".to_string()),
                acp_stdio_launch_command: Some(AcpLaunchCommand {
                    binary: PathBuf::from("/bin/sh"),
                    args: vec!["-c".to_string(), format!(": > '{}'", ran.display())],
                }),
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

    /// Wait for the next `ah branch create` and check that it was a launch's
    /// and was refused, and that no agent was started.
    async fn assert_refused(&mut self, way: &str) -> anyhow::Result<()> {
        let kept = self.root.path().join("branch-create");
        let mut said = String::new();
        for _ in 0..500 {
            if let Ok(text) = std::fs::read_to_string(&kept) {
                std::fs::remove_file(&kept)?;
                said = text;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.log.record(format_args!("{way}: {said}"));
        assert!(
            said.lines().any(|line| line == ah_core::branch_ops::FOR_LAUNCH_OPTION),
            "{way}: the branch is asked for as a launch's: {said}"
        );
        assert!(
            said.contains(REFUSED),
            "{way}: the launch is refused: {said}"
        );
        for left in ["agent-launched", "agent-ran"] {
            assert!(
                !self.root.path().join(left).exists(),
                "{way}: no agent is started ({left})"
            );
        }
        Ok(())
    }

    /// Wait for `session_id` to end and check that it failed and that its own
    /// events say why.
    async fn assert_session_says_why(&mut self, session_id: &str) -> anyhow::Result<()> {
        let mut status = SessionStatus::Queued;
        for _ in 0..600 {
            status = self.client.get_session(session_id).await?.status;
            if status.is_terminal() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(status, SessionStatus::Failed, "the session fails");
        // The event follows the status by a moment.
        let mut events = String::new();
        for _ in 0..200 {
            events =
                self.client.get_session_events_history(session_id, Some(200)).await?.to_string();
            if events.contains(REFUSED) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the session's events say why it was refused: {events}");
    }
}

/// `ah`, with a copy of what `ah branch create` was told and said in
/// `<root>/branch-create`, and a mark in `<root>` when an agent is launched.
fn recorder_script(ah: &Path, root: &Path) -> String {
    format!(
        "#!/bin/sh\n\
         root='{root}'\n\
         if [ \"$1\" = branch ] && [ \"$2\" = create ]; then\n\
           '{ah}' \"$@\" > \"$root/out\" 2> \"$root/err\"; code=$?\n\
           {{ printf '%s\\n' \"$@\"; cat \"$root/err\"; }} > \"$root/partial\"\n\
           mv \"$root/partial\" \"$root/branch-create\"\n\
           cat \"$root/out\"; cat \"$root/err\" >&2; exit \"$code\"\n\
         fi\n\
         if [ \"$1\" = agent ] && [ \"$2\" = start ]; then : > \"$root/agent-launched\"; fi\n\
         exec '{ah}' \"$@\"\n",
        root = root.display(),
        ah = ah.display(),
    )
}

fn init_repository(repo: &Path) -> anyhow::Result<()> {
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "fixture@example.test"],
        &["config", "commit.gpgsign", "false"],
        &["commit", "-q", "--allow-empty", "-m", "base"],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .reliable_output()?;
        anyhow::ensure!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// `POST /api/v1/tasks`.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_servers_task_on_the_interpose_provider_is_refused() -> anyhow::Result<()> {
    let mut world = World::start("task").await?;
    let created = world.client.create_task(&world.task()).await?;
    world.assert_refused("task").await?;
    world.assert_session_says_why(&created.session_ids[0]).await
}

/// `POST /api/v1/sessions/{id}/branch`: the fork takes its parent's provider.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_fork_on_the_interpose_provider_is_refused() -> anyhow::Result<()> {
    let mut world = World::start("fork").await?;
    let parent = world.client.create_task(&world.task()).await?.session_ids.remove(0);
    world.assert_refused("the fork's parent").await?;
    world.assert_session_says_why(&parent).await?;

    let snapshot = world
        .client
        .create_session_fs_snapshot(
            &parent,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await?;
    let fork = world
        .client
        .branch_session(
            &parent,
            &SessionBranchRequest {
                snapshot_id: Some(snapshot.id),
                injected_message: Some("go on".to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await?;
    world.assert_refused("fork").await?;
    world.assert_session_says_why(&fork.id).await
}

/// An occurrence of a scheduled task, as the server's scheduler starts it.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_scheduled_task_on_the_interpose_provider_is_refused() -> anyhow::Result<()> {
    let mut world = World::start("scheduled").await?;
    let now = chrono::Utc::now();
    let task = ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        name: "on-interpose".to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 0 1 1 *".into(),
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: serde_json::to_value(world.task())?,
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    };
    ScheduledTasksStore::new(&world.pool).create_task(&task).await?;
    let trigger = format!(
        "{}/api/v1/scheduled-tasks/{}/trigger",
        world.base_url, task.id
    );
    let response = reqwest::Client::new().post(trigger).json(&serde_json::json!({})).send().await?;
    assert!(
        response.status().is_success(),
        "the task is triggered: {response:?}"
    );
    world.assert_refused("scheduled task").await
}
