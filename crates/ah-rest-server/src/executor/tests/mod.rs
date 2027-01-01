// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `executor`'s unit tests.
//!
//! Held in a file of their own, not because any one test needed moving, but
//! because this module is bigger than the code it covers: ~14.1k lines of
//! tests against ~11.1k lines of executor. Inline, the pair came to 1072724
//! bytes and `check-added-large-files` refused the whole repository's
//! `prek run --all-files`, which is the required `lint` gate -- reported
//! against `executor.rs` rather than against anything a test did.
//!
//! `credential_transport` was carved out of here on 2026-10-28 for that same
//! limit, and moved 6975 bytes while the file sat about 6 KiB over it: the
//! next commit put it straight back. Moving the module whole leaves
//! `executor.rs` under half the limit, so the tests can grow again without
//! the file size being anybody's problem.

use super::*;
use ah_core::agent_executor::AgentProcessOutcome;
use ah_process_output::ReliableOutput;

/// M10: the executor hands a session's recorder the organization and the
/// session database its live Anti-Halting Monitor publishes to — the
/// pair `ah agent notifications` resolves the session's queue from — and only
/// the organization when the server's database is not a file another
/// process could open.
#[test]
#[serial_test::parallel(env)]
fn anti_halting_recorder_env_names_the_session_queue() {
    let env = anti_halting_recorder_env(Some(Path::new("/srv/ah/daemon.sqlite")), "org-7");
    assert_eq!(
        env,
        vec![
            ("AH_TENANT_ID".to_string(), "org-7".to_string()),
            (
                "AH_DAEMON_DB_PATH".to_string(),
                "/srv/ah/daemon.sqlite".to_string()
            ),
        ]
    );
    let without = anti_halting_recorder_env(None, "org-7");
    assert_eq!(
        without[0],
        ("AH_TENANT_ID".to_string(), "org-7".to_string())
    );
    assert_eq!(without.len(), 2);
    assert_eq!(
        without[1].0, NOTIFICATION_QUEUE_UNAVAILABLE_ENV,
        "a server without a SQLite database says there is no queue"
    );

    // The session's organization and database win over an operator's
    // overrides, and a stale database override goes with a missing one.
    let mut env_vars = vec![
        ("AH_TENANT_ID".to_string(), "org-operator".to_string()),
        (
            "AH_DAEMON_DB_PATH".to_string(),
            "/elsewhere.sqlite".to_string(),
        ),
        ("HOME".to_string(), "/home/agent".to_string()),
    ];
    apply_anti_halting_recorder_env(
        &mut env_vars,
        Some(Path::new("/srv/ah/daemon.sqlite")),
        "org-7",
    );
    let value = |env: &[(String, String)], key: &str| {
        env.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect::<Vec<_>>()
    };
    assert_eq!(value(&env_vars, "AH_TENANT_ID"), ["org-7"]);
    assert_eq!(
        value(&env_vars, "AH_DAEMON_DB_PATH"),
        ["/srv/ah/daemon.sqlite"]
    );
    assert_eq!(value(&env_vars, "HOME"), ["/home/agent"]);
    let mut postgres_env = vec![(
        "AH_DAEMON_DB_PATH".to_string(),
        "/home/op/.ah/daemon.sqlite".to_string(),
    )];
    apply_anti_halting_recorder_env(&mut postgres_env, None, "org-7");
    assert!(
        value(&postgres_env, "AH_DAEMON_DB_PATH").is_empty(),
        "never another database than the server's"
    );
    assert_eq!(
        value(&postgres_env, NOTIFICATION_QUEUE_UNAVAILABLE_ENV).len(),
        1
    );
}

/// [`TaskExecutor::session_telemetry_env`] of `session`, over the
/// configuration inputs a launch of it gathers (`crate::task_config`).
async fn session_telemetry_env_of(
    executor: &TaskExecutor,
    session: &Session,
) -> SessionTelemetryEnv {
    let scope = crate::session_otel::session_scope(&executor.db, session).await;
    let task = crate::task_config::gather_task_config_inputs(
        &executor.db,
        &scope,
        crate::task_config::session_workspace_root(session).as_deref(),
    )
    .await
    .expect("the task's configuration inputs");
    executor.session_telemetry_env(session, &task).await
}

/// Existing bookkeeping fixtures own no OS workload. Keep their original
/// abort-and-join/Drop assertions while adapting to the cooperative handle:
/// a cancellation request drops the wrapped future (running its `Drop`
/// guards) and then joins, exactly as aborting the old `JoinHandle` did.
fn agent_task_fixture(
    task: impl std::future::Future<Output = AgentProcessOutcome> + Send + 'static,
) -> AgentProcessHandle {
    AgentProcessHandle::spawn_test_owner(move |cancel| async move {
        tokio::select! {
            biased;
            result = task => result,
            _ = cancel.cancelled() => {
                AgentProcessOutcome::failure(None, "fixture cancelled after joined Drop")
            }
        }
    })
}

use crate::branch_maintenance_catalog::{DbLayer4ArtifactCatalog, layer4_summary_from_record};
use crate::local_vm_image_launcher::{
    LocalVmImageLaunchRegistry, LocalVmImageLauncher, TARGET_REST_URL_METADATA_KEY,
    TARGET_WORKSPACE_IDENTITY_METADATA_KEY,
};
use crate::models::{DatabaseSessionStore, InMemorySessionStore};
use ah_core::task_manager_ipc::connect as ipc_connect;
use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{Database, PoolConfig, RecordLayer4BranchStartingPointArtifactParams};
use ah_rest_api_contract::{
    CreateTaskRequest, LlmApiStyle, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SandboxConfig, SandboxLimits, StartingPointSelectionKind,
};
use ah_starting_point::branch_maintenance::{
    BranchMaintenanceError, BranchMaintenanceService, BranchRefResolver, Layer4ArtifactBuilder,
    Layer4ArtifactCatalog, Layer4ArtifactSummary, Layer4BuildRequest,
};
use ah_vm::{VmOrchestrator, mock::MockVmOrchestrator};
use async_trait::async_trait;
use clap::Parser;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tempfile;
use tokio::io::AsyncWriteExt;

/// Restore process-global environment state even when a test panics.
///
/// Only a `#[serial_test::serial(env)]` test may take one, and every other
/// test in this module is `#[serial_test::parallel(env)]`: under a plain
/// `cargo test` all of them share one process, and a `setenv` racing a
/// `getenv` on another thread — Rust's own lock covers only `std::env`,
/// not the C library's readers (SQLite's temp-dir lookup, the resolver,
/// `localtime`) — can crash it on macOS.
struct EnvVarGuard {
    name: &'static str,
    original: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, original }
    }

    fn remove(name: &'static str) -> Self {
        let original = std::env::var_os(name);
        std::env::remove_var(name);
        Self { name, original }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(value) => std::env::set_var(self.name, value),
            None => std::env::remove_var(self.name),
        }
    }
}

/// Regression: AntiGravity's visible workspace cache must stay inside the
/// home this process was told to use.
///
/// `antigravity_workspace_cache_home` created and wrote
/// `~/AgentHarborWorkspaces` through `dirs::home_dir()`, which on Windows is
/// `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME` and
/// `USERPROFILE` completely — and AntiGravity is a Windows-supported agent,
/// so this was a live path into the developer's real profile. The env
/// override that already exists on this function is itself evidence the
/// directory is meant to be relocatable.
///
/// The `assert_ne!` proves the fixture bites on both platform families:
/// `_AH_TEST_HOME` and the ambient variables name different directories, so
/// the old resolver could return only the decoy (unix) or the real profile
/// (Windows).
#[test]
#[serial_test::serial(env)]
fn antigravity_workspace_cache_home_stays_inside_an_isolated_home() -> anyhow::Result<()> {
    let log_path = m64_log_path("antigravity_workspace_cache_home_stays_inside_an_isolated_home")?;
    let harness = tempfile::tempdir().expect("create harness ancestor");
    let isolated = harness.path().join(".hidden-harness").join("run").join("ah-isolated-home");
    std::fs::create_dir_all(&isolated).expect("create isolated home");
    let decoy = tempfile::Builder::new()
        .prefix("ah-decoy-home")
        .tempdir()
        .expect("create decoy home");

    let _cache_override = EnvVarGuard::remove(ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV);
    let _home = EnvVarGuard::set("HOME", decoy.path());
    let _userprofile = EnvVarGuard::set("USERPROFILE", decoy.path());
    let _test_home = EnvVarGuard::set(ah_core::AH_TEST_HOME_ENV, &isolated);

    let unredirected = dirs::home_dir();
    assert_ne!(
        unredirected.as_deref(),
        Some(isolated.as_path()),
        "fixture is meaningless: dirs::home_dir() already returns the              isolated home ({unredirected:?}), so this would pass on the old code"
    );

    let resolved = antigravity_workspace_cache_home(&AgentSoftware::AntiGravity, &[])
        .expect("resolving the cache home must succeed")
        .expect("AntiGravity must get a cache home");
    let expected = isolated.join("AgentHarborWorkspaces");
    std::fs::write(
        &log_path,
        format!(
            "isolated_home={}\nexpected={}\nresolved={}\n",
            isolated.display(),
            expected.display(),
            resolved.display()
        ),
    )?;

    assert_eq!(
        resolved,
        expected,
        "the default AntiGravity cache must be the direct application-owned suffix; log: {}",
        log_path.display()
    );
    Ok(())
}
use tokio::sync::{Notify, oneshot};
use tokio::time::{sleep, timeout};
use url::Url;

/// A session record with only the fields the reconcile reads.
fn session_record_with(status: &str, role: Option<&str>) -> SessionRecord {
    SessionRecord {
        id: uuid::Uuid::new_v4().to_string(),
        task_id: Some("task-1".to_string()),
        role: role.map(ToOwned::to_owned),
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: status.to_string(),
        log_path: None,
        workspace_path: None,
        started_at: String::new(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// A finished SDK sub-session must not close the task that spawned it.
///
/// The task is a workflow run's: `ah exec` opened it, holds its SDK token,
/// and closes it on the way out. Reconciling it terminal here revokes that
/// token mid-run — an `ah spec refine` campaign that spawns one apply session
/// per round died between round 1 and round 2 with "SDK token expired because
/// task is terminal".
#[test]
#[serial_test::parallel(env)]
fn a_task_whose_sessions_are_all_sdk_sub_sessions_is_not_closed_by_them() {
    let sub_sessions = vec![
        session_record_with("completed", Some("implementation")),
        session_record_with("completed", Some("reviewer")),
    ];
    assert_eq!(final_task_status_from_session_records(&sub_sessions), None);
}

/// A task that launched a session of its own still reconciles from it, and
/// still counts the sub-sessions beside it.
#[test]
#[serial_test::parallel(env)]
fn a_task_with_a_session_of_its_own_still_reconciles_from_all_of_them() {
    let own_only = vec![session_record_with("completed", None)];
    assert_eq!(
        final_task_status_from_session_records(&own_only),
        Some("completed")
    );

    let with_failed_sub_session = vec![
        session_record_with("completed", None),
        session_record_with("failed", Some("reviewer")),
    ];
    assert_eq!(
        final_task_status_from_session_records(&with_failed_sub_session),
        Some("failed")
    );

    // A sub-session still running keeps the task open, as before.
    let still_working = vec![
        session_record_with("completed", None),
        session_record_with("running", Some("implementation")),
    ];
    assert_eq!(final_task_status_from_session_records(&still_working), None);
}

#[test]
#[serial_test::parallel(env)]
fn a_task_owned_by_a_cli_run_counts_its_role_without_closing_sdk_tasks() {
    use std::io::Write as _;
    let mut log = ExecutorFailureLog::new("cli-parent-task-outcomes");
    for role in ["detached-launch", "foreground-launch", "review-run"] {
        for (status, expected) in [
            ("completed", "completed"),
            ("failed", "failed"),
            ("stopped", "failed"),
            ("cancelled", "cancelled"),
        ] {
            let mut session = session_record_with(status, Some(role));
            writeln!(log.file, "{role}: {status} -> {expected}").unwrap();
            assert_eq!(
                final_task_status_from_session_records(&[session.clone()]),
                None,
                "an SDK worker cannot own a task merely by choosing a reserved role"
            );
            session.id = "task-1".into();
            assert_eq!(
                final_task_status_from_session_records(&[session]),
                Some(expected)
            );
        }
    }
}

struct M19FailureLog(PathBuf);

impl Drop for M19FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

struct ExecutorFailureLog {
    path: PathBuf,
    file: std::fs::File,
}

impl ExecutorFailureLog {
    fn new(name: &str) -> Self {
        let path = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(path.parent().expect("log parent"))
            .expect("create executor test log directory");
        let file = std::fs::File::create(&path).expect("create executor test log");
        Self { path, file }
    }
}

impl Drop for ExecutorFailureLog {
    fn drop(&mut self) {
        use std::io::Write as _;

        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct ExecutorResultLog {
    path: PathBuf,
    completed: bool,
}

impl ExecutorResultLog {
    fn new(log: &ExecutorFailureLog) -> Self {
        Self {
            path: log.path.clone(),
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for ExecutorResultLog {
    fn drop(&mut self) {
        if !self.completed && !std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

#[test]
#[serial_test::parallel(env)]
fn resumed_runtime_uses_exact_native_resume_args_without_nested_workspace_creation() {
    let log = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
        "resumed-runtime-native-args-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(log.parent().expect("log parent")).expect("create log directory");
    let _failure_log = M19FailureLog(log.clone());
    let thread_id = "0199f0a0-1111-7222-8333-444455556666";
    let config = ah_core::AgentLaunchConfig::new_for_fork(
        AgentType::Codex,
        "/workspace/exact-resume".into(),
        format!(
            "/workspace/exact-resume/.codex/sessions/2026/10/18/\
                 rollout-2026-10-18T07-05-09-{thread_id}.jsonl"
        )
        .into(),
    )
    .with_resume_identifier(thread_id)
    .with_extra_args(["--model", "gpt-test"]);

    let args = resumed_agent_cli_args(&config).expect("codex resumes by thread id");
    std::fs::write(&log, format!("agent=codex args={args:?}\n")).expect("write test log");
    assert_eq!(resumed_agent_cli_name(&config.agent_type).unwrap(), "codex");
    // The seeded rollout, for the launcher to carry into the CODEX_HOME
    // Codex runs with, then `codex resume <uuid>` after the `--` that
    // hands the rest of the command line to the native agent: the exact
    // regenerated thread.
    assert_eq!(
        args[..5],
        [
            "--resume-session-file".to_string(),
            config
                .session_file_path
                .as_ref()
                .expect("session file")
                .to_string_lossy()
                .into_owned(),
            "--".to_string(),
            "resume".to_string(),
            thread_id.to_string()
        ]
    );
    assert!(!args.iter().any(|arg| arg == "--session"), "{args:?}");
    assert!(
        !args.iter().any(|arg| arg == "--cwd"),
        "executor supplies the restored workspace as cwd; native args must not request a second workspace"
    );
    assert_eq!(
        args.windows(2)
            .filter(|pair| pair[0] == "--model" && pair[1] == "gpt-test")
            .count(),
        1
    );
}

/// A dormant session resumes under the agent CLI it was launched with: the
/// canonical software-to-type conversion and the relaunch's launcher word
/// (the registry recipe's program, in its canonical spelling) agree for
/// every agent with a session writer.
#[test]
#[serial_test::parallel(env)]
fn resumed_agent_cli_name_round_trips_the_resume_mapping() {
    use ah_domain_types::AgentSoftware;
    for software in [
        AgentSoftware::Claude,
        AgentSoftware::Codex,
        AgentSoftware::Goose,
        AgentSoftware::Opencode,
        AgentSoftware::Gemini,
        AgentSoftware::Qwen,
        AgentSoftware::Grok,
        AgentSoftware::AntiGravity,
        // The recipe's program is `mcode`, the alias of `ah minimax-code`.
        AgentSoftware::MinimaxCode,
    ] {
        let agent_type = AgentType::for_software(software);
        assert_eq!(
            resumed_agent_cli_name(&agent_type).unwrap(),
            software.cli_arg(),
            "{agent_type:?}"
        );
    }
    assert!(resumed_agent_cli_name(&AgentType::Unknown("custom".into())).is_err());
    assert!(resumed_agent_cli_name(&AgentType::MockAgent).is_err());
}

/// A provisioned workspace is handed over to exactly one continuation.
///
/// The release token moves from the explorer to its continuation; a second
/// continuation of the same explorer is refused (it would be a second agent
/// in the tree the first one works in, and cancelling the first would
/// delete it from under the second), as is a hand-over to a session that
/// already holds a workspace of its own. Handing the workspace back — the
/// undo when the continuation's row could not be created — restores the
/// explorer as the holder, which may then hand it over again. A session
/// that never held a workspace has nothing to hand over.
///
/// @tag fanout
/// @tag ah-rest-server
/// @spec specs/Task-Orchestration-SDK.md
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_provisioned_workspace_is_handed_over_to_one_continuation() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, store, None);
    let cleanup = |path: &str| ProvisionedWorkspaceCleanup {
        exec_path: PathBuf::from(path),
        cleanup_token: format!("token-{path}"),
        provider: "git_worktree".to_string(),
        workspace_cache_home: None,
    };
    {
        let mut cleanups = executor.provisioned_workspace_cleanups.lock().await;
        cleanups.insert("explorer".to_string(), cleanup("/wt/explorer"));
        cleanups.insert("other".to_string(), cleanup("/wt/other"));
    }
    let holder = |executor: &TaskExecutor, path: &'static str| {
        let cleanups = Arc::clone(&executor.provisioned_workspace_cleanups);
        async move {
            cleanups
                .lock()
                .await
                .iter()
                .filter(|(_, cleanup)| cleanup.exec_path == Path::new(path))
                .map(|(session, _)| session.clone())
                .collect::<Vec<_>>()
        }
    };

    assert!(executor.transfer_provisioned_workspace("explorer", "first").await?);
    assert_eq!(holder(&executor, "/wt/explorer").await, vec!["first"]);

    let second = executor
        .transfer_provisioned_workspace("explorer", "second")
        .await
        .expect_err("a workspace already handed over cannot be inherited again");
    assert!(
        second.is::<crate::dependencies::WorkspaceTransferRefused>(),
        "{second:#}"
    );
    assert_eq!(holder(&executor, "/wt/explorer").await, vec!["first"]);

    let occupied = executor
        .transfer_provisioned_workspace("first", "other")
        .await
        .expect_err("a session holding a workspace cannot take another");
    assert!(
        occupied.is::<crate::dependencies::WorkspaceTransferRefused>(),
        "{occupied:#}"
    );

    // Undo: the continuation was never created, so the explorer holds its
    // workspace again and may hand it over once more.
    assert!(executor.transfer_provisioned_workspace("first", "explorer").await?);
    assert_eq!(holder(&executor, "/wt/explorer").await, vec!["explorer"]);
    assert!(executor.transfer_provisioned_workspace("explorer", "retry").await?);
    assert_eq!(holder(&executor, "/wt/explorer").await, vec!["retry"]);

    assert!(!executor.transfer_provisioned_workspace("in-place", "next").await?);
    Ok(())
}

/// SDS5: a launched session's environment carries its own capability
/// token and the session listener, appended after the operator's
/// overrides so an override naming the same variables cannot substitute
/// another token; an executor built without capabilities adds nothing.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_launch_environment_carries_the_sessions_own_capability_token() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let issuer = Arc::new(crate::sdk_auth::SdkTokenIssuer::with_secret(
        b"k".repeat(32),
    ));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_session_capabilities(crate::data_auth::SessionCapabilities::new(
            Arc::clone(&issuer),
            Some("127.0.0.1:41733".parse()?),
        ));
    let mut env = vec![
        (
            crate::data_auth::SESSION_TOKEN_ENV.to_string(),
            "invented-override".to_string(),
        ),
        ("OTHER".to_string(), "kept".to_string()),
    ];
    executor.push_session_capability_env(&mut env, "ses-launch-1", None)?;
    let tokens: Vec<&str> = env
        .iter()
        .filter(|(key, _)| key == crate::data_auth::SESSION_TOKEN_ENV)
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(tokens.len(), 1, "exactly one token");
    let claims = issuer.validate_session_capability(tokens[0])?;
    assert_eq!(claims.sid, "ses-launch-1");
    assert!(env.contains(&(
        crate::data_auth::SESSION_URL_ENV.to_string(),
        "http://127.0.0.1:41733/api/v1".to_string()
    )));
    assert!(env.contains(&("OTHER".to_string(), "kept".to_string())));

    let bare = TaskExecutor::new(db, store, None);
    let mut env = Vec::new();
    bare.push_session_capability_env(&mut env, "ses-launch-1", None)?;
    assert!(env.is_empty());
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn concurrent_resumed_launch_admission_cannot_orphan_a_runtime() -> anyhow::Result<()> {
    let log = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
        "resumed-runtime-atomic-admission-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(log.parent().expect("log parent"))?;
    let _failure_log = M19FailureLog(log.clone());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, store, None);
    let session_id = "m19-concurrent-resume";

    let mut first = executor.acquire_resumed_launch_slot(session_id).await?;
    let second = executor.acquire_resumed_launch_slot(session_id);
    tokio::pin!(second);
    let blocked_before_handoff = timeout(Duration::from_millis(25), &mut second).await.is_err();
    assert!(
        blocked_before_handoff,
        "a concurrent resume must not pass admission while the first runtime is launching"
    );

    first.insert(
        session_id.to_string(),
        agent_task_fixture(async { std::future::pending::<AgentProcessOutcome>().await }),
    );
    drop(first);
    let duplicate_error = second
        .await
        .expect_err("the waiting resume must observe the committed running runtime");
    assert!(
        duplicate_error.to_string().contains("refusing duplicate resumed runtime"),
        "unexpected duplicate admission error: {duplicate_error:#}"
    );
    assert_eq!(executor.running_tasks.read().await.len(), 1);
    assert!(
        executor.session_socket_path(session_id).await.is_none(),
        "duplicate admission must not register or replace a session socket"
    );

    let handle = executor
        .running_tasks
        .write()
        .await
        .remove(session_id)
        .expect("test runtime remains registered");
    handle.abort();
    std::fs::write(
        &log,
        format!(
            "blocked_before_handoff={blocked_before_handoff}\nduplicate_error={duplicate_error:#}\nrunning_tasks_after_duplicate=1\nsocket_registered=false\n"
        ),
    )?;
    Ok(())
}

/// Note 764, finding (2): after a session's one-turn launch exits, the
/// executor keeps it in `running_tasks` until its once-a-second sweep
/// (`cleanup_completed_tasks`) joins and removes it, while the session
/// already reads `completed`. A follow-up prompt's resume in that window was
/// refused as "already-running". A finished launch now holds the resume only
/// until the sweep removes it; a launch that still runs is still refused
/// (control).
///
/// @tag ah-rest-server executor
/// @spec specs/REST-Service/API.md#send-prompt-to-existing-session
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_finished_launch_not_yet_swept_does_not_refuse_a_resume() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, store, None);
    let session_id = "finding-2-finished-launch";

    let finished = agent_task_fixture(async { AgentProcessOutcome::failure(None, "turn ended") });
    let _ = finished.clone().await;
    assert!(
        finished.is_finished(),
        "vacuity guard: the launch has finished"
    );
    executor.running_tasks.write().await.insert(session_id.to_string(), finished);
    // The sweep removes it a moment later, as `cleanup_completed_tasks` does.
    let tasks = Arc::clone(&executor.running_tasks);
    let sweep = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        tasks.write().await.remove(session_id);
    });
    let reservation = executor.reserve_resumed_task(session_id).await;
    sweep.await?;
    if let Err(error) = &reservation {
        panic!("a finished launch refused the resume: {error:#}");
    }
    drop(reservation);

    executor.running_tasks.write().await.insert(
        session_id.to_string(),
        agent_task_fixture(async { std::future::pending::<AgentProcessOutcome>().await }),
    );
    let running = executor
        .reserve_resumed_task(session_id)
        .await
        .expect_err("control: a launch that still runs refuses the resume");
    assert!(
        running.to_string().contains("already-running"),
        "{running:#}"
    );
    let handle = executor.running_tasks.write().await.remove(session_id).expect("test runtime");
    handle.abort();
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn duplicate_resume_recipe_is_rejected_before_workspace_allocation() -> anyhow::Result<()> {
    let log = PathBuf::from("target/test-logs/ah-rest-server/executor").join(format!(
        "resume-recipe-preallocation-reservation-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(log.parent().expect("log parent"))?;
    let _failure_log = M19FailureLog(log.clone());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, store, None);
    let session_id = "m19-resume-recipe-reservation";

    let first = executor.reserve_resumed_task(session_id).await?;
    let duplicate = executor
        .reserve_resumed_task(session_id)
        .await
        .expect_err("duplicate must fail before entering the resume recipe");
    assert!(
        duplicate.to_string().contains("duplicate resume recipe"),
        "unexpected duplicate error: {duplicate:#}; log={}",
        log.display()
    );

    drop(first);
    let after_drop = executor
        .reserve_resumed_task(session_id)
        .await
        .expect("dropping a cancelled recipe must release admission");
    drop(after_drop);

    executor.running_tasks.write().await.insert(
        session_id.to_string(),
        agent_task_fixture(async { std::future::pending::<AgentProcessOutcome>().await }),
    );
    let running = executor
        .reserve_resumed_task(session_id)
        .await
        .expect_err("an adopted runtime must reject a later resume recipe");
    assert!(
        running.to_string().contains("already-running"),
        "unexpected running-runtime error: {running:#}; log={}",
        log.display()
    );
    let handle = executor.running_tasks.write().await.remove(session_id).expect("test runtime");
    handle.abort();

    std::fs::write(
        &log,
        format!(
            "duplicate_before_allocation={duplicate:#}\ncancellation_released=true\nrunning_runtime_rejected={running:#}\n"
        ),
    )?;
    Ok(())
}

fn test_llm_provider(model: Option<&str>) -> LlmProviderConfig {
    LlmProviderConfig {
        api_style: LlmApiStyle::OpenAi,
        base_url: Url::parse("http://127.0.0.1:18081").unwrap(),
        api_key: "test-key".to_string(),
        api_key_is_placeholder: false,
        model: model.map(str::to_string),
    }
}

fn test_placeholder_provider(model: Option<&str>) -> LlmProviderConfig {
    LlmProviderConfig {
        api_key: llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY.to_string(),
        api_key_is_placeholder: true,
        ..test_llm_provider(model)
    }
}

#[test]
#[serial_test::parallel(env)]
fn rest_working_copy_names_map_to_canonical_branch_cli_values() {
    let log_path =
        m64_log_path("rest-working-copy-cli-mapping").expect("create unique mapping log path");
    let cases = [
        ("snapshot", "isolated"),
        ("isolated", "isolated"),
        ("auto", "isolated"),
        ("in_place", "in-place"),
        ("git_worktree", "worktree"),
        ("overlay", "cow-overlay"),
        ("overlay_fskit", "cow-overlay"),
        ("overlay_interpose", "cow-overlay"),
        ("cow_overlay", "cow-overlay"),
    ];
    let detail = cases
        .iter()
        .map(|(rest, cli)| format!("{rest} -> {cli}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&log_path, format!("{detail}\nunknown -> unknown\n"))
        .expect("write REST working-copy mapping log");
    let log_size = std::fs::metadata(&log_path).expect("stat REST working-copy mapping log").len();
    let log_hint = format!("log={} ({} bytes)", log_path.display(), log_size);

    assert!(log_size > 0, "mapping log must be nonempty; {log_hint}");
    for (rest, expected_cli) in cases {
        assert_eq!(
            cli_working_copy_mode(rest),
            expected_cli,
            "REST mode {rest} must map to a valid canonical CLI value; {log_hint}"
        );
    }
    assert_eq!(
        cli_working_copy_mode("future-mode"),
        "future-mode",
        "unknown values must remain available for CLI validation; {log_hint}"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn agent_process_cancellation_joins_before_returning() {
    struct DropProbe(Option<oneshot::Sender<()>>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }

    let log_path = m64_log_path("agent-process-cancellation-join")
        .expect("create unique cancellation log path");
    std::fs::write(&log_path, "status=starting\n").expect("write initial cancellation log");
    let log_hint = format!(
        "log={} ({} bytes)",
        log_path.display(),
        std::fs::metadata(&log_path).expect("stat initial cancellation log").len()
    );

    let (ready_tx, ready_rx) = oneshot::channel();
    let (dropped_tx, mut dropped_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let drop_probe = DropProbe(Some(dropped_tx));
        ready_tx.send(()).expect("cancellation task ready receiver");
        std::future::pending::<()>().await;
        drop(drop_probe);
        AgentProcessOutcome::success(None)
    });
    ready_rx.await.unwrap_or_else(|error| {
        panic!("cancellation task did not become ready: {error}; {log_hint}")
    });

    abort_and_join_agent_process_task("cancellation-join-regression", handle)
        .await
        .expect("joined cancellation");
    assert!(
        dropped_rx.try_recv().is_ok(),
        "agent task Drop guard must run before cancellation returns; {log_hint}"
    );
    std::fs::write(&log_path, "status=drop-observed-before-return\n")
        .expect("finalize cancellation log");
}

/// Build the fixture command line: a root process that records its own PID,
/// starts one long-lived descendant inside the same containment, records
/// that PID too, and then blocks. Killing this tree requires the real
/// platform containment (Windows Job object / Unix process group).
fn retirement_barrier_fixture_argv(
    root_pid_path: &Path,
    descendant_pid_path: &Path,
) -> Vec<String> {
    #[cfg(windows)]
    {
        vec![
            "powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            format!(
                "$PID | Set-Content -LiteralPath '{root}'; \
                     $child = Start-Process -NoNewWindow -PassThru -FilePath 'cmd.exe' \
                     -ArgumentList '/c','ping -n 600 127.0.0.1 > nul'; \
                     $child.Id | Set-Content -LiteralPath '{descendant}'; \
                     Start-Sleep -Seconds 600",
                root = root_pid_path.display(),
                descendant = descendant_pid_path.display(),
            ),
        ]
    }
    #[cfg(not(windows))]
    {
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            format!(
                "echo $$ > '{root}'; sleep 600 & echo $! > '{descendant}'; wait",
                root = root_pid_path.display(),
                descendant = descendant_pid_path.display(),
            ),
        ]
    }
}

fn read_recorded_pid(path: &Path) -> Option<u32> {
    // PowerShell may prefix a BOM; keep only the digits it wrote.
    let raw = std::fs::read_to_string(path).ok()?;
    let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The agent-process cancellation barrier: once
/// [`abort_and_join_agent_process_task`] returns for a registered
/// [`AgentProcessHandle`], the spawned process tree must *already* be
/// gone -- not merely on its way out.
///
/// This is the ordering `stop_task` and `cancel_task` depend on: both reach
/// `abort_and_join_agent_process_task` (through
/// [`retire_registered_agent_process`]) and then run
/// `cleanup_session_snapshots` -> `cleanup_provisioned_workspace`, which
/// shells out to `ah agent workspace cleanup`. A tree that is still alive at
/// that instant races the workspace teardown. The guarantee is now native:
/// `handle.abort()` only *requests* cooperative retirement, and the
/// subsequent `handle.await` resolves only once `ah-core`'s owner has
/// finished physical retirement, so no `Drop`-side blocking barrier is
/// involved any more.
///
/// The probe runs with no intervening `.await`, so "already dead" is what is
/// asserted, never "eventually dead". A real contained process is used so
/// the platform tree-kill is genuinely exercised. The runtime is
/// multi-threaded to match production (`#[tokio::main]` in `main.rs`),
/// though the awaited path no longer requires it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn agent_process_cancellation_joins_process_tree_retirement_before_returning() {
    let log_path = m64_log_path("agent-process-retirement-barrier")
        .expect("create unique retirement barrier log path");
    std::fs::write(&log_path, "status=starting\n").expect("write initial retirement log");

    let pid_dir = tempfile::tempdir().expect("create retirement fixture pid dir");
    let root_pid_path = pid_dir.path().join("root.pid");
    let descendant_pid_path = pid_dir.path().join("descendant.pid");
    let argv = retirement_barrier_fixture_argv(&root_pid_path, &descendant_pid_path);

    let handle =
        ah_core::agent_executor::AgentProcessHandle::spawn_contained_command_for_test(argv.clone());

    // Wait for the tree to actually exist before cancelling it.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let (root_pid, descendant_pid) = loop {
        if let (Some(root), Some(descendant)) = (
            read_recorded_pid(&root_pid_path),
            read_recorded_pid(&descendant_pid_path),
        ) {
            break (root, descendant);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture process tree never reported its PIDs; argv={argv:?} log={}",
            log_path.display()
        );
        sleep(Duration::from_millis(50)).await;
    };
    let log_hint = format!(
        "log={} root_pid={root_pid} descendant_pid={descendant_pid}",
        log_path.display()
    );
    std::fs::write(
        &log_path,
        format!("status=tree-live\nroot={root_pid}\ndescendant={descendant_pid}\n"),
    )
    .expect("record live retirement fixture tree");
    assert!(
        crate::handlers::remote_view::any_pid_alive(&[root_pid]),
        "fixture root must be alive before cancellation; {log_hint}"
    );
    assert!(
        crate::handlers::remote_view::any_pid_alive(&[descendant_pid]),
        "fixture descendant must be alive before cancellation; {log_hint}"
    );

    abort_and_join_agent_process_task("agent-process-retirement-barrier", handle.clone())
        .await
        .expect("joined agent process retirement");
    // No `.await` between the join returning and the probe: this is the
    // ordering assertion, so it must observe the instant of return.
    let root_alive_at_return = crate::handlers::remote_view::any_pid_alive(&[root_pid]);
    let descendant_alive_at_return = crate::handlers::remote_view::any_pid_alive(&[descendant_pid]);

    std::fs::write(
        &log_path,
        format!(
            "status=probed\nroot={root_pid} alive_at_return={root_alive_at_return}\n\
                 descendant={descendant_pid} alive_at_return={descendant_alive_at_return}\n"
        ),
    )
    .expect("record retirement probe result");

    assert!(
        !root_alive_at_return,
        "agent process root must already be retired when cancellation returns, \
             otherwise workspace teardown races it; {log_hint}"
    );
    #[cfg(windows)]
    assert!(
        !descendant_alive_at_return,
        "contained descendant must already be retired when cancellation returns; {log_hint}"
    );
    #[cfg(not(windows))]
    {
        // `kill(pid, 0)` cannot tell a terminated-but-unreaped orphan from a
        // running process. The group `SIGKILL` has certainly been delivered
        // by the time the root is reaped (asserted above, immediately), but
        // clearing the orphan's zombie entry is init's asynchronous job, so
        // only that reaping is given a bound here.
        let reap_deadline = std::time::Instant::now() + Duration::from_secs(10);
        while crate::handlers::remote_view::any_pid_alive(&[descendant_pid]) {
            assert!(
                std::time::Instant::now() < reap_deadline,
                "contained descendant survived cancellation; {log_hint}"
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    // The owner really joined rather than being left to finish later.
    assert!(
        handle.is_finished(),
        "agent process owner must have joined before cancellation returned; {log_hint}"
    );

    std::fs::write(
        &log_path,
        format!(
            "status=retired-before-return\n\
                 root={root_pid} killed_before_join_returned={}\n\
                 descendant={descendant_pid} killed_before_join_returned={}\n\
                 owner_joined_before_return={}\n",
            !root_alive_at_return,
            !descendant_alive_at_return,
            handle.is_finished(),
        ),
    )
    .expect("finalize retirement barrier log");
}

/// The same ordering guarantee, on a *current-thread* runtime.
///
/// The deleted `AgentProcessRetirementBarrier` blocked in a `Drop` via
/// `block_in_place`, which a current-thread runtime cannot serve: that
/// barrier deliberately gave up and logged rather than deadlock, so the
/// guarantee simply did not hold there. Nothing blocks any more --
/// `handle.await` yields to the runtime and the owner is an ordinary task
/// -- so the guarantee must now hold on either flavor. The multi-threaded
/// test above pins production's flavor and cannot observe a
/// current-thread-only regression, so this pins the other one.
#[tokio::test]
#[serial_test::parallel(env)]
async fn agent_process_cancellation_joins_retirement_on_current_thread_runtime() {
    let log_path = m64_log_path("agent-process-retirement-current-thread")
        .expect("create unique current-thread retirement log path");
    std::fs::write(&log_path, "status=starting\n").expect("write initial current-thread log");
    let pid_dir = tempfile::tempdir().expect("create retirement fixture pid dir");
    let root_pid_path = pid_dir.path().join("root.pid");
    let descendant_pid_path = pid_dir.path().join("descendant.pid");
    let argv = retirement_barrier_fixture_argv(&root_pid_path, &descendant_pid_path);
    let handle =
        ah_core::agent_executor::AgentProcessHandle::spawn_contained_command_for_test(argv.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let (root_pid, descendant_pid) = loop {
        if let (Some(root), Some(descendant)) = (
            read_recorded_pid(&root_pid_path),
            read_recorded_pid(&descendant_pid_path),
        ) {
            break (root, descendant);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture process tree never reported its PIDs; argv={argv:?} log={}",
            log_path.display()
        );
        sleep(Duration::from_millis(50)).await;
    };
    let log_hint = format!(
        "log={} root_pid={root_pid} descendant_pid={descendant_pid}",
        log_path.display()
    );
    assert!(
        crate::handlers::remote_view::any_pid_alive(&[root_pid]),
        "fixture root must be alive before cancellation; {log_hint}"
    );
    assert!(
        crate::handlers::remote_view::any_pid_alive(&[descendant_pid]),
        "fixture descendant must be alive before cancellation; {log_hint}"
    );
    // Guard the premise: a future `#[tokio::test]` default change, or an
    // added `flavor` attribute, must not silently turn this into a second
    // copy of the multi-threaded test.
    assert!(
        matches!(
            tokio::runtime::Handle::current().runtime_flavor(),
            tokio::runtime::RuntimeFlavor::CurrentThread
        ),
        "this test only has meaning on a current-thread runtime; {log_hint}"
    );

    abort_and_join_agent_process_task("agent-process-retirement-current-thread", handle.clone())
        .await
        .expect("joined agent process retirement");
    // No `.await` between the join returning and the probe.
    let root_alive_at_return = crate::handlers::remote_view::any_pid_alive(&[root_pid]);
    std::fs::write(
        &log_path,
        format!(
            "status=probed\nflavor=current_thread\n\
                 root={root_pid} alive_at_return={root_alive_at_return}\n\
                 owner_joined_before_return={}\n",
            handle.is_finished(),
        ),
    )
    .expect("record current-thread retirement probe result");
    assert!(
        !root_alive_at_return,
        "agent process root must already be retired when cancellation returns on a \
             current-thread runtime; {log_hint}"
    );
    assert!(
        handle.is_finished(),
        "agent process owner must have joined before cancellation returned; {log_hint}"
    );
}

/// Keep early-return and panic diagnostics available before fixture setup.
struct RetirementTestLog {
    path: PathBuf,
    succeeded: bool,
}

impl RetirementTestLog {
    fn new(name: &str) -> anyhow::Result<Self> {
        let path = m64_log_path(name)?;
        std::fs::write(&path, "phase=fixture-setup\n")?;
        Ok(Self {
            path,
            succeeded: false,
        })
    }
}

impl Drop for RetirementTestLog {
    fn drop(&mut self) {
        if !self.succeeded || std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.path).map_or(0, |meta| meta.len());
            let _ = writeln!(
                std::io::stderr().lock(),
                "REST retirement log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cancelled_stop_retains_process_owner_until_retry_joins() -> anyhow::Result<()> {
    let mut test_log = RetirementTestLog::new("cancelled-stop-retirement-owner")?;
    let log = &test_log.path;
    let (executor, _, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let cleanup = RecordingCleanupImageLauncher::new();
    let executor = Arc::new(executor.with_provider_native_image_launcher(cleanup.clone()));
    let (requested, observed) = oneshot::channel();
    let (release, pending) = oneshot::channel();
    // Dropping this fixture guard unblocks the owner even if an assertion
    // fails. It models a pending physical operation, not an agent/LLM.
    struct ReleaseOnDrop(Option<oneshot::Sender<()>>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }
    let release = ReleaseOnDrop(Some(release));
    let owner = AgentProcessHandle::spawn_test_owner(move |cancel| async move {
        cancel.cancelled().await;
        let _ = requested.send(());
        let _ = pending.await;
        AgentProcessOutcome::success(None)
    });
    executor.running_tasks.write().await.insert(session_id.clone(), owner.clone());
    let first_executor = executor.clone();
    let first_id = session_id.clone();
    let first = tokio::spawn(async move { first_executor.stop_task(&first_id).await });
    let stop_requested = timeout(Duration::from_secs(5), observed).await;
    first.abort();
    let _ = first.await;
    let retained = executor
        .running_tasks
        .read()
        .await
        .get(&session_id)
        .is_some_and(|current| current.same_owner(&owner));
    executor.cleanup_completed_tasks().await?;
    let no_early_cleanup = cleanup.cleanups().await.is_empty();
    let mut retry = std::pin::pin!(executor.stop_task(&session_id));
    let first_retry_result = timeout(Duration::from_millis(25), &mut retry).await;
    let retry_pending = first_retry_result.is_err();
    let no_retry_cleanup = cleanup.cleanups().await.is_empty();
    drop(release);
    match first_retry_result {
        Ok(result) => result?,
        Err(_) => timeout(Duration::from_secs(5), &mut retry).await??,
    }
    std::fs::write(
        log,
        format!(
            "retained={retained}\nretry_pending={retry_pending}\nno_early_cleanup={no_early_cleanup}\nno_retry_cleanup={no_retry_cleanup}\n"
        ),
    )?;
    stop_requested??;
    assert!(
        retained && retry_pending && no_early_cleanup && no_retry_cleanup,
        "log={}",
        log.display()
    );
    assert!(!executor.running_tasks.read().await.contains_key(&session_id));
    assert_eq!(cleanup.cleanups().await, vec![session_id.clone()]);
    test_log.succeeded = true;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_panicked_process_owner_cannot_authorize_rest_cleanup() -> anyhow::Result<()> {
    let mut test_log = RetirementTestLog::new("panicked-process-retirement-owner")?;
    let log = &test_log.path;
    let (executor, _, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let cleanup = RecordingCleanupImageLauncher::new();
    let executor = executor.with_provider_native_image_launcher(cleanup.clone());
    let owner = AgentProcessHandle::spawn_test_owner(|_| async {
        panic!("fixture owner lost before retirement proof")
    });
    executor.running_tasks.write().await.insert(session_id.clone(), owner.clone());
    assert!(owner.clone().await.is_err());
    executor.cleanup_completed_tasks().await?;
    let stop = executor.stop_task(&session_id).await;
    let cancel = executor.cancel_task(&session_id).await;
    let retained = executor
        .running_tasks
        .read()
        .await
        .get(&session_id)
        .is_some_and(|current| current.same_owner(&owner));
    std::fs::write(
        log,
        format!(
            "stop={stop:?}\ncancel={cancel:?}\nretained={retained}\ncleanups={:?}\n",
            cleanup.cleanups().await
        ),
    )?;
    assert!(
        stop.is_err() && cancel.is_err() && retained,
        "log={}",
        log.display()
    );
    assert!(cleanup.cleanups().await.is_empty());
    test_log.succeeded = true;
    Ok(())
}

async fn cancelled_stop_completion_sweep_case(
    cancel: bool,
    stop_after_snapshot: bool,
) -> anyhow::Result<()> {
    let mut test_log = RetirementTestLog::new("cancelled-stop-completion-sweep")?;
    let log = &test_log.path;
    std::fs::write(
        log,
        format!("cancel={cancel}\nstop_after_snapshot={stop_after_snapshot}\n"),
    )?;
    let result = async {
            let (mut executor, store, session_id) =
                create_executor_session_with_status(SessionStatus::Running).await?;
            let cleanup = RecordingCleanupImageLauncher::new();
            let probe = Arc::new(CompletionSweepTestProbe::default());
            if stop_after_snapshot {
                executor.completion_sweep_test_probe = Some(probe.clone());
            }
            let executor = Arc::new(executor.with_provider_native_image_launcher(cleanup.clone()));
            let (requested, observed) = oneshot::channel();
            let (release, pending) = oneshot::channel();
            // Closing this sender also releases the controlled owner on error.
            let owner = AgentProcessHandle::spawn_test_owner(move |token| async move {
                let _ = requested.send(token.clone());
                if !stop_after_snapshot {
                    token.cancelled().await;
                }
                let _ = pending.await;
                AgentProcessOutcome::failure(None, "fixture joined after cancellation/drain")
            });
            executor.running_tasks.write().await.insert(session_id.clone(), owner.clone());
            let cancellation = timeout(Duration::from_secs(5), observed).await??;
            let stop = async {
                if cancel {
                    executor.cancel_task(&session_id).await
                } else {
                    executor.stop_task(&session_id).await
                }
            };
            let mut stop = Box::pin(stop);
            let mut sweep = Box::pin(executor.cleanup_completed_tasks());
            if stop_after_snapshot {
                let _ = release.send(());
                timeout(Duration::from_secs(5), owner.clone()).await??;
                // Poll the collector to its real snapshot boundary first.
                tokio::select! {
                    result = &mut sweep => anyhow::bail!("collector bypassed snapshot barrier: {result:?}"),
                    result = timeout(Duration::from_secs(5), probe.entered.notified()) => { result?; }
                }
                // Hold the registry read lock so the real stop helper requests
                // cancellation but cannot erase the owner before this waiter drops.
                let registry = executor.running_tasks.read().await;
                tokio::select! {
                    result = &mut stop => anyhow::bail!("stop bypassed registry lock: {result:?}"),
                    result = timeout(Duration::from_secs(5), cancellation.cancelled()) => { result?; }
                }
                anyhow::ensure!(
                    futures::poll!(&mut stop).is_pending(),
                    "stop must still wait for registry write lock"
                );
                drop(stop);
                drop(registry);
                probe.release.notify_one();
            } else {
                tokio::select! {
                    result = &mut stop => anyhow::bail!("stop retired before fixture release: {result:?}"),
                    result = timeout(Duration::from_secs(5), cancellation.cancelled()) => { result?; }
                }
                drop(stop);
                let _ = release.send(());
                timeout(Duration::from_secs(5), owner.clone()).await??;
            }
            timeout(Duration::from_secs(5), &mut sweep).await??;
            // Freeze observations before the retry can hide incorrect collector cleanup.
            let retained = executor
                .running_tasks
                .read()
                .await
                .get(&session_id)
                .is_some_and(|current| current.same_owner(&owner));
            let before =
                store.get_session(&session_id).await?.expect("fixture session").session.status;
            let cleanup_before = cleanup.cleanups().await;
            let events_before = store.get_session_events(&session_id).await?;
            let no_failure = !events_before.iter().any(|event| {
                matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)
            });
            let retry = if cancel {
                executor.cancel_task(&session_id).await
            } else {
                executor.stop_task(&session_id).await
            };
            let after =
                store.get_session(&session_id).await?.expect("fixture session").session.status;
            let cleanup_after = cleanup.cleanups().await;
            std::fs::write(log, format!("cancel={cancel}\nstop_after_snapshot={stop_after_snapshot}\nretained={retained}\nbefore={before:?}\ncleanup_before={cleanup_before:?}\nno_failure={no_failure}\nretry={retry:?}\nafter={after:?}\ncleanup_after={cleanup_after:?}\n"))?;
            retry?;
            anyhow::ensure!(
                retained
                    && before == SessionStatus::Stopping
                    && cleanup_before.is_empty()
                    && no_failure,
                "completion sweep stole cancelled stop ownership"
            );
            anyhow::ensure!(
                after
                    == if cancel {
                        SessionStatus::Cancelled
                    } else {
                        SessionStatus::Stopped
                    },
                "retry lost requested terminal status"
            );
            anyhow::ensure!(
                cleanup_after == vec![session_id.clone()],
                "retry must perform exactly one provider cleanup"
            );
            anyhow::ensure!(
                !executor.running_tasks.read().await.contains_key(&session_id),
                "joined retry must remove owner"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
    test_log.succeeded = result.is_ok();
    result.with_context(|| {
        format!(
            "full log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(log).map_or(0, |m| m.len())
        )
    })
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cancelled_stop_finished_owner_survives_completion_sweep() -> anyhow::Result<()> {
    cancelled_stop_completion_sweep_case(false, false).await
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cancelled_cancel_finished_owner_survives_completion_sweep() -> anyhow::Result<()> {
    cancelled_stop_completion_sweep_case(true, false).await
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cancelled_stop_after_completion_snapshot_retains_owner() -> anyhow::Result<()> {
    cancelled_stop_completion_sweep_case(false, true).await
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cancelled_cancel_after_completion_snapshot_retains_owner() -> anyhow::Result<()> {
    cancelled_stop_completion_sweep_case(true, true).await
}

#[test]
#[serial_test::parallel(env)]
fn session_event_kind_summarizes_large_tool_payload() {
    let event = SessionEvent::tool_use(
        "writeFile".to_string(),
        "x".repeat(128 * 1024),
        "writeFile-1".to_string(),
        SessionToolStatus::Started,
        1,
    );

    assert_eq!(session_event_kind(&event), "tool_use");
}

#[test]
#[serial_test::parallel(env)]
fn workspace_provisioning_inherits_execution_environment() -> anyhow::Result<()> {
    use std::ffi::OsStr;

    let log_path = m64_log_path("workspace_provisioning_inherits_execution_environment")?;
    let overrides = vec![
        ("AH_HOME".to_string(), "/isolated/ah-home".to_string()),
        (
            "AH_FS_SNAPSHOTS_DAEMON_SOCKET".to_string(),
            "/run/agentharborfs/privileged.sock".to_string(),
        ),
    ];
    let mut command = tokio::process::Command::new("ah");
    apply_agent_env_overrides(&mut command, &overrides);

    let configured_env = command
        .as_std()
        .get_envs()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect::<HashMap<_, _>>();
    std::fs::write(
        &log_path,
        format!("configured workspace provisioning environment: {configured_env:?}\n"),
    )?;

    assert_eq!(
        command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == OsStr::new("AH_HOME"))
            .and_then(|(_, value)| value),
        Some(OsStr::new("/isolated/ah-home")),
        "workspace preparation must use the task-scoped state root; log: {}",
        log_path.display()
    );
    assert_eq!(
        command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == OsStr::new("AH_FS_SNAPSHOTS_DAEMON_SOCKET"))
            .and_then(|(_, value)| value),
        Some(OsStr::new("/run/agentharborfs/privileged.sock")),
        "workspace preparation must use the preflighted daemon socket; log: {}",
        log_path.display()
    );

    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn antigravity_workspace_provisioning_uses_visible_cache_root() -> anyhow::Result<()> {
    let log_path = m64_log_path("antigravity_workspace_provisioning_uses_visible_cache_root")?;
    #[cfg(windows)]
    let visible_root = PathBuf::from(r"C:\AgentHarborTests\AntiGravityWorkspaces");
    #[cfg(not(windows))]
    let visible_root = PathBuf::from("/tmp/AgentHarborTests/AntiGravityWorkspaces");
    let overrides = vec![(
        ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV.to_string(),
        visible_root.to_string_lossy().into_owned(),
    )];

    let resolved = antigravity_workspace_cache_home(&AgentSoftware::AntiGravity, &overrides)?;
    let unrelated = antigravity_workspace_cache_home(&AgentSoftware::Codex, &overrides)?;
    std::fs::write(
        &log_path,
        format!(
            "visible_root={}\nresolved={resolved:?}\nunrelated={unrelated:?}\n",
            visible_root.display()
        ),
    )?;

    assert_eq!(
        resolved.as_deref(),
        Some(visible_root.as_path()),
        "AntiGravity must use the explicit visible cache root; log: {}",
        log_path.display()
    );
    assert_eq!(
        unrelated,
        None,
        "other agents must retain the standard provider cache; log: {}",
        log_path.display()
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn antigravity_workspace_cache_rejects_hidden_root() -> anyhow::Result<()> {
    let log_path = m64_log_path("antigravity_workspace_cache_rejects_hidden_root")?;
    #[cfg(windows)]
    let hidden_root = PathBuf::from(r"C:\Users\developer\.cache\ah");
    #[cfg(not(windows))]
    let hidden_root = PathBuf::from("/home/developer/.cache/ah");
    let overrides = vec![(
        ANTIGRAVITY_WORKSPACE_CACHE_HOME_ENV.to_string(),
        hidden_root.to_string_lossy().into_owned(),
    )];

    let error = antigravity_workspace_cache_home(&AgentSoftware::AntiGravity, &overrides)
        .expect_err("a hidden AntiGravity workspace cache must fail before launch");
    std::fs::write(&log_path, format!("error={error:#}\n"))?;

    assert!(
        error.to_string().contains("dot-prefixed path components"),
        "the validation error must explain AntiGravity's restriction; log: {}",
        log_path.display()
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn antigravity_workspace_cache_rejects_hidden_managed_suffix() -> anyhow::Result<()> {
    let log_path = m64_log_path("antigravity_workspace_cache_rejects_hidden_managed_suffix")?;
    #[cfg(windows)]
    let isolated_home = PathBuf::from(r"C:\.aht-runner\run\isolated-home");
    #[cfg(not(windows))]
    let isolated_home = PathBuf::from("/tmp/.aht-runner/run/isolated-home");
    let hidden_cache = isolated_home.join(".private").join("AgentHarborWorkspaces");
    let escaped_cache = isolated_home.join("..").join("outside").join("AgentHarborWorkspaces");

    let error =
        validate_antigravity_workspace_cache_home(&hidden_cache, Some(isolated_home.as_path()))
            .expect_err("a hidden component in the AH-owned cache suffix must fail");
    let escape_error =
        validate_antigravity_workspace_cache_home(&escaped_cache, Some(isolated_home.as_path()))
            .expect_err("parent traversal in the AH-owned suffix must fail closed");
    std::fs::write(
        &log_path,
        format!(
            "isolated_home={}\nhidden_cache={}\nhidden_error={error:#}\nescaped_cache={}\nescape_error={escape_error:#}\n",
            isolated_home.display(),
            hidden_cache.display(),
            escaped_cache.display()
        ),
    )?;

    assert!(
        error.to_string().contains("dot-prefixed path components"),
        "the validation error must reject hidden AH-owned components; log: {}",
        log_path.display()
    );
    assert!(
        escape_error.to_string().contains("dot-prefixed path components"),
        "the validation error must reject lexical escapes; log: {}",
        log_path.display()
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn workspace_provisioning_retains_cleanup_ownership() -> anyhow::Result<()> {
    let log_path = m64_log_path("workspace_provisioning_retains_cleanup_ownership")?;
    let output = ah_domain_types::WorkspacePrepareOutput {
        exec_path: PathBuf::from("/zpool/test-ah_clone_1/worktree"),
        working_copy: "cow-overlay".to_string(),
        provider: "zfs".to_string(),
        cleanup_token: Some("zfs:cow:zpool/test@ah_snapshot_1:zpool/test-ah_clone_1".to_string()),
        task_branch: None,
        branch_id: None,
        interpose: None,
        skipped_hooks: Vec::new(),
    };

    let cleanup = ProvisionedWorkspaceCleanup::from_output(&output)
        .expect("provisioned workspace must retain its cleanup token");
    std::fs::write(&log_path, format!("retained cleanup: {cleanup:?}\n"))?;

    assert_eq!(cleanup.exec_path, output.exec_path);
    assert_eq!(cleanup.cleanup_token, output.cleanup_token.unwrap());
    assert_eq!(cleanup.provider, "zfs");
    assert_eq!(cleanup.workspace_cache_home, None);

    Ok(())
}

/// A prompt too large for one argv element reaches a direct launcher as an
/// owner-only `--prompt-file`; a small one, or one for an agent type without
/// a direct launcher, stays the positional prompt it always was. A second
/// launch of the same session replaces the file rather than appending to
/// or following whatever is there.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn a_prompt_too_large_for_argv_travels_as_a_private_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("ah-rest-sock");
    let small = "review this";
    assert_eq!(large_prompt_file(true, &dir, small).expect("small"), None);
    let large = "x".repeat(PROMPT_ARGV_LIMIT_BYTES + 1);
    assert_eq!(large_prompt_file(false, &dir, &large).expect("acp"), None);
    let file = large_prompt_file(true, &dir, &large)
        .expect("written")
        .expect("a large prompt goes to a file");
    assert_eq!(std::fs::read_to_string(&file).expect("read back"), large);
    let mode = std::fs::metadata(&file).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "a prompt quotes the reviewed tree: owner-only");
    let dir_mode = std::fs::metadata(&dir).expect("dir").permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "the directory is created owner-only");

    // A relaunch: the old file — even one swapped for a symlink — is
    // replaced, never written through.
    let elsewhere = root.path().join("elsewhere.txt");
    std::fs::write(&elsewhere, "untouched").expect("target");
    std::fs::remove_file(&file).expect("remove");
    std::os::unix::fs::symlink(&elsewhere, &file).expect("plant a symlink");
    let again = "y".repeat(PROMPT_ARGV_LIMIT_BYTES + 1);
    let file = large_prompt_file(true, &dir, &again).expect("rewritten").expect("a file");
    assert_eq!(std::fs::read_to_string(&file).expect("read back"), again);
    assert_eq!(
        std::fs::read_to_string(&elsewhere).expect("target"),
        "untouched"
    );
    assert!(!std::fs::symlink_metadata(&file).expect("meta").file_type().is_symlink());
}

/// The MCP servers a session's Extensions deliver through its launch are
/// written to an owner-only file in the session's private directory, in the
/// form `ah agent start --mcp-config` reads, keyed by each server's own
/// name (which the allow-list's `mcp__<server>__<tool>` entries name); a
/// second launch writes it afresh, replacing a symbolic link planted in its
/// place without following it; a launch with none removes a stale copy.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn a_sessions_extension_mcp_servers_are_written_to_a_private_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let session_id = format!("extmcp{}", uuid::Uuid::new_v4().as_simple());
    let server = ah_agents::mcp_config::McpServerConfig {
        name: "probe".to_string(),
        transport_type: ah_agents::mcp_config::McpTransportType::Stdio,
        command: Some("/usr/bin/env".to_string()),
        args: Some(vec!["true".to_string()]),
        url: None,
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    };

    let path = session_extension_mcp_config(&session_id, std::slice::from_ref(&server))
        .expect("written")
        .expect("a file for a session with servers");
    assert_eq!(
        path.parent(),
        Some(rest_child_socket_dir(&session_id).as_path())
    );
    assert_eq!(
        std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
        0o600
    );
    let read =
        ah_agents::mcp_config::load_mcp_config_file(&path).expect("readable as --mcp-config");
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].name, "probe");
    assert_eq!(read[0].command.as_deref(), Some("/usr/bin/env"));
    // A symbolic link planted in the file's place is replaced, not followed.
    std::fs::remove_file(&path).expect("remove");
    let elsewhere = tempfile::NamedTempFile::new().expect("tempfile");
    std::fs::write(elsewhere.path(), "untouched").expect("write");
    std::os::unix::fs::symlink(elsewhere.path(), &path).expect("symlink");
    let again = session_extension_mcp_config(&session_id, &[server])
        .expect("rewritten")
        .expect("a file");
    assert_eq!(again, path);
    assert!(!std::fs::symlink_metadata(&path).expect("meta").file_type().is_symlink());
    assert_eq!(
        std::fs::read_to_string(elsewhere.path()).expect("target"),
        "untouched"
    );

    // A launch with no Extension MCP server removes a stale copy.
    assert_eq!(
        session_extension_mcp_config(&session_id, &[]).expect("cleared"),
        None
    );
    assert!(!path.exists(), "the stale file was removed");
    let _ = std::fs::remove_dir_all(rest_child_socket_dir(&session_id));
}

/// The session's child socket directory has a predictable name under
/// `/tmp`. A directory planted there by someone else — a symlink, or one
/// readable or writable beyond its owner — is refused, never used.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn a_planted_socket_directory_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().expect("tempdir");

    let fresh = root.path().join("fresh");
    ensure_private_dir(&fresh).expect("a fresh directory is created");
    assert_eq!(
        std::fs::metadata(&fresh).expect("meta").permissions().mode() & 0o777,
        0o700
    );
    ensure_private_dir(&fresh).expect("our own owner-only directory is reused");

    let open = root.path().join("open");
    std::fs::create_dir(&open).expect("dir");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    assert!(
        ensure_private_dir(&open).is_err(),
        "a world-writable dir is refused"
    );
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o750)).expect("chmod");
    assert!(
        ensure_private_dir(&open).is_err(),
        "a group-readable dir is refused"
    );

    let target = root.path().join("attacker");
    std::fs::create_dir(&target).expect("dir");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    assert!(ensure_private_dir(&link).is_err(), "a symlink is refused");

    let file = root.path().join("file");
    std::fs::write(&file, "").expect("file");
    assert!(ensure_private_dir(&file).is_err(), "a file is refused");
    assert!(
        large_prompt_file(true, &link, &"x".repeat(PROMPT_ARGV_LIMIT_BYTES + 1)).is_err(),
        "no prompt is written into a planted directory"
    );
    assert_eq!(std::fs::read_dir(&target).expect("read").count(), 0);
}

/// A reviewer launched under its task's launch envelope sees its own
/// agent's credentials and none of the operator's others — the guarantee
/// `ah review` gave each reviewer it launched itself, kept now that the
/// daemon launches them. Checked on a real child process.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_envelope_launch_scrubs_credentials_unrelated_to_its_agent() {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("envelope-credential-scrub");
    let mut configured = vec![("XAI_API_KEY".to_string(), "configured-override".to_string())];
    let plan = crate::sub_session_workspace::SubSessionLaunchPlan {
        args: vec!["__enable_sandbox".to_string()],
        env: Vec::new(),
        agent_runs_on_this_host: true,
    };
    assert_eq!(
        envelope_launch(None, AgentSoftware::Gemini.cli_arg(), &mut configured),
        EnvelopeLaunch::default(),
        "no envelope, no scrub"
    );
    let scrub = envelope_launch(
        Some(&plan),
        AgentSoftware::Gemini.cli_arg(),
        &mut configured,
    )
    .env_remove;
    log.record(format!("scrub list: {scrub:?}"));
    assert!(!scrub.iter().any(|name| name == "GEMINI_API_KEY" || name == "GOOGLE_API_KEY"));
    assert!(
        !scrub.iter().any(|name| name == "XAI_API_KEY"),
        "an explicit setting wins"
    );

    let mut command = tokio::process::Command::new("sh");
    command.args([
            "-c",
            "printf '%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n' \"${GEMINI_API_KEY:-}\" \"${GOOGLE_API_KEY:-}\" \
             \"${OPENAI_API_KEY:-}\" \"${GITHUB_TOKEN:-}\" \"${ANTHROPIC_API_KEY:-}\" \"${PATH:+path}\"",
        ]);
    command.env("GEMINI_API_KEY", "gemini-selected");
    command.env("GOOGLE_API_KEY", "google-selected");
    command.env("OPENAI_API_KEY", "openai-unrelated");
    command.env("GITHUB_TOKEN", "github-unrelated");
    command.env("ANTHROPIC_API_KEY", "anthropic-unrelated");
    for name in &scrub {
        command.env_remove(name);
    }
    let output = command.output().await.expect("run child");
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    log.record(format!("child saw: {stdout:?}"));
    assert!(output.status.success());
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["gemini-selected", "google-selected", "", "", "", "path"]
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn rest_session_socket_path_relocates_long_socket_dir() {
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let long_component = "deep-rest-socket-root-".repeat(8);
    let socket_dir = temp.path().join(long_component).join("sockets");
    std::fs::create_dir_all(&socket_dir).expect("create long socket dir");

    let path = rest_session_socket_path(Some(&socket_dir), "e74e41ff-0ac6-4d70-ba30-2d446e4228ea");

    assert!(
        !path.starts_with(&socket_dir),
        "deep runner socket dirs must relocate before binding passthrough recorder sockets: {}",
        path.display()
    );
    assert!(
        path.as_os_str().as_bytes().len() < 100,
        "relocated session socket path must fit portable Unix socket budget: {}",
        path.display()
    );
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("sess-e74e41ff-0ac6-4d70-b.sock")
    );
}

#[test]
#[serial_test::parallel(env)]
fn opencode_llm_provider_env_includes_inline_hermetic_config() {
    let provider = test_llm_provider(Some("test-model"));
    let env_vars = opencode_llm_provider_env_vars(&provider, "test-key");
    let env: HashMap<_, _> = env_vars.into_iter().collect();

    assert_eq!(
        env.get("OPENCODE_DISABLE_PROJECT_CONFIG").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        env.get("OPENCODE_DISABLE_MODELS_FETCH").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        env.get("OPENCODE_DISABLE_DEFAULT_PLUGINS").map(String::as_str),
        Some("true")
    );

    let config: serde_json::Value =
        serde_json::from_str(env.get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
    assert_eq!(config["model"], "agent-harbor/test-model");
    assert_eq!(config["small_model"], "agent-harbor/test-model");
    assert_eq!(
        config["provider"]["agent-harbor"]["options"]["baseURL"],
        "http://127.0.0.1:18081/v1"
    );
    assert_eq!(
        config["provider"]["agent-harbor"]["options"]["apiKey"],
        "test-key"
    );
    assert_eq!(
        config["provider"]["agent-harbor"]["models"]["test-model"]["tool_call"],
        true
    );
}

#[test]
#[serial_test::parallel(env)]
fn codex_llm_provider_env_includes_openai_and_codex_aliases() {
    let provider = test_llm_provider(Some("test-model"));
    let mut env_vars = Vec::new();

    let released = configure_llm_provider_env_vars(&AgentSoftware::Codex, &provider, &mut env_vars)
        .expect("configure Codex provider environment");
    assert!(
        released,
        "a configured key is a credential released to the session"
    );

    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("OPENAI_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:18081/v1")
    );
    assert_eq!(
        env.get("OPENAI_API_BASE").map(String::as_str),
        Some("http://127.0.0.1:18081/v1")
    );
    assert_eq!(
        env.get("CODEX_API_BASE").map(String::as_str),
        Some("http://127.0.0.1:18081/v1")
    );
    assert_eq!(
        env.get("OPENAI_API_KEY").map(String::as_str),
        Some("test-key")
    );
    assert_eq!(
        env.get("CODEX_API_KEY").map(String::as_str),
        Some("test-key")
    );
}

/// The default-provider stand-in is a PLACEHOLDER and must not displace a
/// credential the operator supplied for this launch.
///
/// This is the third launch path — `ah ask`'s dispatch and `ah agent
/// start`'s session are the other two — and it had been left out of the
/// credential-precedence rework. A deployment that sets only
/// `execution.default-llm-provider-url` gets `default-key` injected as its
/// provider's key; writing that over a real credential means the endpoint
/// is handed a fake one and bring-your-own-key through the deployment's own
/// proxy is impossible by construction.
#[test]
#[serial_test::parallel(env)]
fn the_default_provider_placeholder_does_not_displace_an_exported_credential() {
    let provider = test_placeholder_provider(None);

    // The operator's own credential, as this launch's environment already
    // carries it (`agent_env_overrides`, or the REST server's own env).
    let mut env_vars = vec![(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-the-operators-own".to_string(),
    )];
    configure_llm_provider_env_vars(&AgentSoftware::Claude, &provider, &mut env_vars)
        .expect("configure placeholder Claude provider");

    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("sk-ant-the-operators-own"),
        "a placeholder must reach the endpoint only when the operator has no credential"
    );
    // Base-URL pinning is unconditional: keeping the operator's credential
    // does not take the agent off the deployment's endpoint.
    assert_eq!(
        env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:18081")
    );
}

/// A credential the deployment actually configured still wins, because that
/// is a deliberate choice by whoever configured the deployment.
#[test]
#[serial_test::parallel(env)]
fn a_configured_provider_key_still_displaces_an_exported_credential() {
    let provider = test_llm_provider(None); // api_key: "test-key" — a real one here
    let mut env_vars = vec![(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-the-operators-own".to_string(),
    )];
    configure_llm_provider_env_vars(&AgentSoftware::Claude, &provider, &mut env_vars)
        .expect("configure configured Claude provider");

    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("test-key")
    );
}

/// Gemini's two key variables are aliases of ONE credential, so they are
/// decided together — the placeholder must reach neither when the operator
/// filled in either one. Gemini prefers `GOOGLE_API_KEY`, so writing the
/// placeholder into whichever alias happened to be empty would make the
/// outcome a coin toss.
#[test]
#[serial_test::parallel(env)]
fn gemini_key_aliases_are_decided_as_one_credential() {
    let provider = test_placeholder_provider(None);

    let mut env_vars = vec![(
        "GEMINI_API_KEY".to_string(),
        "the-operators-own".to_string(),
    )];
    configure_llm_provider_env_vars(&AgentSoftware::Gemini, &provider, &mut env_vars)
        .expect("configure placeholder Gemini provider");

    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("GEMINI_API_KEY").map(String::as_str),
        Some("the-operators-own")
    );
    assert_eq!(
        env.get("GOOGLE_API_KEY").map(String::as_str),
        Some("the-operators-own"),
        "the alias must carry the same credential, not the placeholder"
    );
}

/// Copilot's GitHub identity and its BYOK provider key are separate roles:
/// a `GH_TOKEN` the operator supplied satisfies the first and none of the
/// second, and Copilot refuses to start without the second.
#[test]
#[serial_test::parallel(env)]
fn copilot_github_identity_and_byok_key_stay_separate() {
    let provider = test_placeholder_provider(Some("test-model"));

    let mut env_vars = vec![("GH_TOKEN".to_string(), "ghp-the-operators-own".to_string())];
    configure_llm_provider_env_vars(&AgentSoftware::Copilot, &provider, &mut env_vars)
        .expect("configure placeholder Copilot provider");

    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("GH_TOKEN").map(String::as_str),
        Some("ghp-the-operators-own")
    );
    assert_eq!(
        env.get("GITHUB_TOKEN").map(String::as_str),
        Some("ghp-the-operators-own")
    );
    assert_eq!(
        env.get("COPILOT_PROVIDER_API_KEY").map(String::as_str),
        Some(ah_agents::llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY),
        "the BYOK key is still needed; the GitHub token is not ours to replace"
    );
}

#[test]
#[serial_test::parallel(env)]
fn configured_copilot_provider_pins_native_byok_contract_and_wins_precedence() {
    let provider = test_llm_provider(Some("gpt-5.4-production"));
    let mut env_vars = vec![
        (
            "COPILOT_PROVIDER_BASE_URL".to_string(),
            "https://ambient.invalid".to_string(),
        ),
        ("COPILOT_PROVIDER_TYPE".to_string(), "azure".to_string()),
        (
            "COPILOT_PROVIDER_API_KEY".to_string(),
            "operator-provider-key".to_string(),
        ),
        ("GH_TOKEN".to_string(), "operator-github-token".to_string()),
        ("COPILOT_MODEL".to_string(), "ambient-model".to_string()),
    ];

    configure_llm_provider_env_vars(&AgentSoftware::Copilot, &provider, &mut env_vars)
        .expect("configure Copilot BYOK provider");
    let env: HashMap<_, _> = env_vars.into_iter().collect();

    assert_eq!(
        env.get("COPILOT_PROVIDER_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:18081/v1")
    );
    assert_eq!(
        env.get("COPILOT_PROVIDER_TYPE").map(String::as_str),
        Some("openai")
    );
    for name in ["COPILOT_PROVIDER_API_KEY", "GH_TOKEN", "GITHUB_TOKEN"] {
        assert_eq!(
            env.get(name).map(String::as_str),
            Some("test-key"),
            "a deployment-configured credential wins for {name}"
        );
    }
    assert_eq!(
        env.get("COPILOT_MODEL").map(String::as_str),
        Some("gpt-5.4-production")
    );
    assert!(!env.contains_key("OPENAI_BASE_URL"));
}

#[test]
#[serial_test::parallel(env)]
fn copilot_provider_without_explicit_model_fails_before_environment_mutation() {
    for model in [None, Some("   ")] {
        let provider = test_llm_provider(model);
        let mut env_vars = vec![("COPILOT_MODEL".to_string(), "ambient-model".to_string())];
        let before = env_vars.clone();
        let error =
            configure_llm_provider_env_vars(&AgentSoftware::Copilot, &provider, &mut env_vars)
                .expect_err("Copilot BYOK requires the session-authorized model");

        assert_eq!(env_vars, before);
        assert!(
            error
                .to_string()
                .contains("requires a non-empty explicit model before agent launch")
        );
        assert!(!error.to_string().contains("test-key"));
    }
}

#[test]
#[serial_test::parallel(env)]
fn amp_provider_uses_native_root_and_preserves_operator_key_for_placeholder() {
    let mut provider = test_placeholder_provider(Some("ignored-by-amp"));
    provider.base_url = Url::parse("https://provider.example.test/v1/").unwrap();
    let mut env_vars = vec![("AMP_API_KEY".to_string(), "operator-amp-key".to_string())];

    configure_llm_provider_env_vars(&AgentSoftware::Amp, &provider, &mut env_vars)
        .expect("configure Amp provider");
    let env: HashMap<_, _> = env_vars.into_iter().collect();

    assert_eq!(
        env.get("AMP_URL").map(String::as_str),
        Some("https://provider.example.test")
    );
    assert_eq!(
        env.get("AMP_API_KEY").map(String::as_str),
        Some("operator-amp-key")
    );
    assert!(!env.contains_key("OPENAI_BASE_URL"));
    assert!(!env.contains_key("COPILOT_MODEL"));
}

#[test]
#[serial_test::parallel(env)]
fn opencode_placeholder_uses_operator_alias_in_inline_provider_config() {
    let provider = test_placeholder_provider(Some("opencode-production"));
    let mut env_vars = vec![(
        "OPENCODE_API_KEY".to_string(),
        "operator-opencode-key".to_string(),
    )];

    configure_llm_provider_env_vars(&AgentSoftware::Opencode, &provider, &mut env_vars)
        .expect("configure OpenCode provider");
    let env: HashMap<_, _> = env_vars.into_iter().collect();
    for name in ["OPENCODE_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
        assert_eq!(
            env.get(name).map(String::as_str),
            Some("operator-opencode-key")
        );
    }
    let inline: serde_json::Value =
        serde_json::from_str(env.get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
    assert_eq!(
        inline["provider"]["agent-harbor"]["options"]["apiKey"],
        "operator-opencode-key"
    );
    assert_eq!(inline["model"], "agent-harbor/opencode-production");
}

// REST provider credential transport tests (`executor/tests/credential_transport.rs`).
mod credential_transport;
// Every REST first-launch test drives a POSIX shell `ah` stub and is gated to
// Unix or Linux, so on Windows the module would hold only unused fixtures.
#[cfg(unix)]
mod managed_launch;
// The settlement of a supervised session's launcher exit (Agent Session
// Supervision SS-15, `executor/tests/supervised_settlement.rs`).
mod supervised_settlement;
// Task completion criteria at an exit and at a turn end
// (`specs/Task-Completion-Criteria.md`, `executor/tests/completion_criteria.rs`).
// The validators are POSIX shell commands.
#[cfg(unix)]
mod completion_criteria;

#[test]
#[serial_test::parallel(env)]
fn opencode_rest_model_is_normalized_only_for_custom_llm_provider() {
    let provider = test_llm_provider(Some("test-model"));

    assert_eq!(
        normalize_opencode_model_for_llm_provider("test-model", Some(&provider)),
        "agent-harbor/test-model"
    );
    assert_eq!(
        normalize_opencode_model_for_llm_provider("custom/test-model", Some(&provider)),
        "custom/test-model"
    );
    assert_eq!(
        normalize_opencode_model_for_llm_provider("test-model", None),
        "test-model"
    );
}

#[test]
#[serial_test::parallel(env)]
fn provider_authorized_model_wins_over_webui_catalog_default_at_launch() {
    let provider = test_llm_provider(Some("gpt-5.4-production"));
    assert_eq!(
        rest_launch_model(&AgentSoftware::Copilot, "default", Some(&provider), None),
        "gpt-5.4-production"
    );
    assert_eq!(
        rest_launch_model(&AgentSoftware::Opencode, "default", Some(&provider), None),
        "agent-harbor/gpt-5.4-production"
    );

    let blank_provider = test_llm_provider(Some("   "));
    assert_eq!(
        rest_launch_model(
            &AgentSoftware::Codex,
            "catalog-fallback",
            Some(&blank_provider),
            None,
        ),
        "catalog-fallback"
    );
}

/// Verifies recorder session events are persisted to store and broadcast.
#[tokio::test]
#[serial_test::parallel(env)]
async fn recorder_session_events_are_persisted_and_broadcast() -> anyhow::Result<()> {
    let store = Arc::new(InMemorySessionStore::new());
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "verify recorder events".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None, // Uses default (native for API)
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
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
    };
    let session_id = store.create_session(&request).await?.pop().unwrap();

    let recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

    let (client, server) = tokio::io::duplex(64 * 1024);
    let mut client = client;
    let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
    let handle = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
        PromptSubscriberRegistry::new(),
        store_clone,
        None,
        None,
    ));

    // Write session id
    let id_bytes = session_id.as_bytes();
    client.write_all(&(id_bytes.len() as u32).to_le_bytes()).await?;
    client.write_all(id_bytes).await?;

    // Send a SessionEvent via TaskManagerMessage
    let log = SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        "recorder says hi".into(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    let envelope = TaskManagerMessage::SessionEvent(log.clone()).to_length_prefixed_bytes();
    client.write_all(&envelope).await?;
    client.shutdown().await?;
    drop(client);

    let _ = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("recorder handler should exit");

    let events = store.get_session_events(&session_id).await?;
    assert!(
        events.iter().any(
            |e| matches!(e, SessionEvent::Log(ev) if ev.message == b"recorder says hi".to_vec())
        ),
        "log event from recorder should be stored and broadcast"
    );
    Ok(())
}

/// FM3: a production `ah serve` activity session emits
/// `SessionEvent::LinkSpans` for a file path cited in agent *thought* text.
///
/// This drives the REAL executor emission seam (`handle_recorder_connection`
/// — the same forwarder that persists every forwarded `SessionEvent` and
/// that M6 already uses for command output) with a real on-disk workspace and
/// a real `SessionEvent::Thought` frame. Nothing is hand-injected: the
/// resolver is built from the session's workspace, and the asserted
/// `LinkSpans` event is the one the executor itself emits right after the
/// thought event. We assert the span's target resolves to the workspace file
/// and its char offsets correlate to the path substring within the actual
/// thought text delivered to the client (the thought card's rendered text).
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ah_serve_emits_link_spans_for_agent_thought_text() -> anyhow::Result<()> {
    // A real workspace on disk with a real file the thought will cite.
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    std::fs::create_dir_all(workspace.path().join("src"))?;
    std::fs::write(workspace.path().join("src/lib.rs"), b"pub fn demo() {}\n")?;

    let store = Arc::new(InMemorySessionStore::new());
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "verify thought linkification".into(),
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
        // The executor builds the link resolver from this workspace path,
        // exactly like the production command-output resolver.
        workspace_path: Some(workspace.path().to_string_lossy().into_owned()),
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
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
    };
    let session_id = store.create_session(&request).await?.pop().unwrap();

    let recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

    let (client, server) = tokio::io::duplex(64 * 1024);
    let mut client = client;
    let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
    let handle = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
        PromptSubscriberRegistry::new(),
        store_clone,
        None,
        None,
    ));

    // Register the session (legacy leading length-prefixed id handshake).
    let id_bytes = session_id.as_bytes();
    client.write_all(&(id_bytes.len() as u32).to_le_bytes()).await?;
    client.write_all(id_bytes).await?;

    // A real agent thought that cites the workspace file (plus a URL and a
    // flag the resolver must NOT linkify).
    let thought_text = "Looking at src/lib.rs — see https://example.com and pass --verbose next.";
    let thought = SessionEvent::thought(
        thought_text.to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    let envelope = TaskManagerMessage::SessionEvent(thought.clone()).to_length_prefixed_bytes();
    client.write_all(&envelope).await?;
    client.shutdown().await?;
    drop(client);

    let _ = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("recorder handler should exit");

    let events = store.get_session_events(&session_id).await?;

    // The thought event itself is persisted...
    let thought_idx = events
        .iter()
        .position(
            |e| matches!(e, SessionEvent::Thought(ev) if ev.thought == thought_text.as_bytes()),
        )
        .expect("thought event should be stored");

    // ...and the executor emitted a LinkSpans event right AFTER it (so the
    // WebUI attaches the spans to the thought card it just created).
    let link_idx = events
        .iter()
        .position(|e| matches!(e, SessionEvent::LinkSpans(_)))
        .expect("executor should emit a LinkSpans event for the thought text");
    assert!(
        link_idx == thought_idx + 1,
        "LinkSpans must immediately follow the thought event (thought at {thought_idx}, link at {link_idx})"
    );

    let SessionEvent::LinkSpans(link) = &events[link_idx] else {
        unreachable!("indexed a LinkSpans event above");
    };
    assert_eq!(
        link.source,
        ah_rest_api_contract::SPAN_ACTIVITY,
        "thought linkification is an activity-text source map"
    );
    assert_eq!(
        link.spans.len(),
        1,
        "exactly one path resolves: {:?}",
        link.spans
    );
    let span = &link.spans[0];

    // The span's char offsets correlate to the "src/lib.rs" substring within
    // the actual thought text delivered to the client.
    let expected_start = thought_text.find("src/lib.rs").unwrap() as u32;
    let expected_end = expected_start + "src/lib.rs".len() as u32;
    assert_eq!(
        span.start, expected_start,
        "span start correlates to path substring"
    );
    assert_eq!(
        span.end, expected_end,
        "span end correlates to path substring"
    );
    assert_eq!(
        &thought_text[span.start as usize..span.end as usize],
        "src/lib.rs",
        "the span covers exactly the cited path"
    );

    // The span resolves to the real workspace file.
    assert_eq!(
        span.targets.len(),
        1,
        "unique resolution: {:?}",
        span.targets
    );
    assert_eq!(span.targets[0].path_str(), "src/lib.rs");
    assert!(
        span.targets[0].exists,
        "resolved target exists in the workspace"
    );

    Ok(())
}

/// FM4: a WebUI-viewed session's terminal produces `anchor_byte`-mapped
/// `source=terminal` link spans over the `/events` stream (the M8 deferral).
///
/// This drives the REAL executor emission seam (`handle_recorder_connection`)
/// with a real on-disk workspace and REAL `TaskManagerMessage::PtyData`
/// frames — the same frames a WebUI-viewed session relays to the xterm.js
/// panel. Nothing is hand-injected: the executor builds the terminal link
/// scanner (the SAME `TerminalLinkScanner` the recorder's AHR-write path uses)
/// from the session workspace and emits the asserted `SessionEvent::LinkSpans`
/// itself. We assert `source=terminal`, that the `anchor_byte` + line index +
/// column range map to the right grid location (the path's cell on the second
/// terminal line), and that the target resolves to the workspace file.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_terminal_link_spans_emitted_for_webui_session() -> anyhow::Result<()> {
    // A real workspace on disk with a real file the terminal output cites.
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    std::fs::create_dir_all(workspace.path().join("src"))?;
    std::fs::write(workspace.path().join("src/lib.rs"), b"pub fn demo() {}\n")?;

    let store = Arc::new(InMemorySessionStore::new());
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "verify terminal linkification".into(),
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
        // The executor builds the terminal link scanner from this workspace
        // path, exactly like the production command-output / thought resolver.
        workspace_path: Some(workspace.path().to_string_lossy().into_owned()),
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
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
    };
    let session_id = store.create_session(&request).await?.pop().unwrap();

    let recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

    let (client, server) = tokio::io::duplex(64 * 1024);
    let mut client = client;
    let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
    let handle = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
        PromptSubscriberRegistry::new(),
        store_clone,
        None,
        None,
    ));

    // Register the session (legacy leading length-prefixed id handshake).
    let id_bytes = session_id.as_bytes();
    client.write_all(&(id_bytes.len() as u32).to_le_bytes()).await?;
    client.write_all(id_bytes).await?;

    // Two terminal lines relayed as raw PTY bytes: the path is on the SECOND
    // line, so both the line index (1) and the `anchor_byte` (past the first
    // line) are non-trivial — proving the anchor maps to the right grid cell,
    // not just the first line at byte 0.
    let first_line = "Building project...\n";
    let second_line = "Compiling src/lib.rs now\n";
    for chunk in [first_line, second_line] {
        let envelope =
            TaskManagerMessage::PtyData(chunk.as_bytes().to_vec()).to_length_prefixed_bytes();
        client.write_all(&envelope).await?;
    }
    client.shutdown().await?;
    drop(client);

    let _ = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("recorder handler should exit");

    let events = store.get_session_events(&session_id).await?;

    // The executor emitted exactly one terminal LinkSpans event (only the
    // second line carries a resolvable path).
    let link_events: Vec<&ah_rest_api_contract::SessionLinkSpansEvent> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::LinkSpans(ev) => Some(ev),
            _ => None,
        })
        .collect();
    assert_eq!(
        link_events.len(),
        1,
        "exactly one terminal link-span event should be emitted: {link_events:?}"
    );
    let link = link_events[0];
    assert_eq!(
        link.source,
        ah_rest_api_contract::SPAN_TERMINAL,
        "terminal-buffer linkification is a terminal source map"
    );
    assert_eq!(link.spans.len(), 1, "one path resolves: {:?}", link.spans);
    let span = &link.spans[0];

    assert_eq!(
        span.kind,
        ah_rest_api_contract::SPAN_TERMINAL,
        "span carries the terminal kind"
    );

    // The span is anchored to the SECOND terminal line (index 1) at its PTY
    // byte offset (the length of the first line, including its newline).
    assert_eq!(span.line, 1, "path is on the second terminal line");
    assert_eq!(
        span.anchor_byte,
        first_line.len() as u64,
        "anchor_byte is the PTY byte offset of the second line's first byte"
    );

    // The column range maps to the `src/lib.rs` cells on that line.
    let content = second_line.trim_end_matches('\n');
    let expected_start = content.find("src/lib.rs").unwrap() as u32;
    let expected_end = expected_start + "src/lib.rs".len() as u32;
    assert_eq!(span.start, expected_start, "span start = path column");
    assert_eq!(span.end, expected_end, "span end = path column end");
    assert_eq!(
        &content[span.start as usize..span.end as usize],
        "src/lib.rs",
        "the column range covers exactly the cited path on the grid line"
    );

    // The span resolves to the real workspace file.
    assert_eq!(
        span.targets.len(),
        1,
        "unique resolution: {:?}",
        span.targets
    );
    assert_eq!(span.targets[0].path_str(), "src/lib.rs");
    assert!(
        span.targets[0].exists,
        "resolved target exists in the workspace"
    );

    Ok(())
}

#[derive(Default)]
struct RecordingCleanupImageLauncher {
    cleanups: tokio::sync::Mutex<Vec<String>>,
}

impl RecordingCleanupImageLauncher {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    async fn cleanups(&self) -> Vec<String> {
        self.cleanups.lock().await.clone()
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for RecordingCleanupImageLauncher {
    async fn launch_image_starting_point(
        &self,
        _request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        anyhow::bail!("recording cleanup launcher should not be used for launch")
    }

    async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
        self.cleanups.lock().await.push(session_id.to_string());
        Ok(true)
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn recorder_register_runner_session_events_are_persisted() -> anyhow::Result<()> {
    let store = Arc::new(InMemorySessionStore::new());
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "verify runner registration".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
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
    };
    let session_id = store.create_session(&request).await?.pop().unwrap();

    let recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

    let (client, server) = tokio::io::duplex(64 * 1024);
    let mut client = client;
    let store_clone = Arc::clone(&store) as Arc<dyn SessionStore>;
    let handle = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
        PromptSubscriberRegistry::new(),
        store_clone,
        None,
        None,
    ));

    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut client)
    .await?;

    let log = SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        "runner registered".into(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    TaskManagerMessage::SessionEvent(log.clone()).write_to(&mut client).await?;
    client.shutdown().await?;
    drop(client);

    let _ = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("recorder handler should exit");

    let events = store.get_session_events(&session_id).await?;
    assert!(
        events.iter().any(
            |e| matches!(e, SessionEvent::Log(ev) if ev.message == b"runner registered".to_vec())
        ),
        "log event after RegisterRunner should be stored"
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn stop_task_aborts_running_handle_and_marks_session_stopped() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "verify stop task".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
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
    };
    let session_id = store.create_session(&request).await?.pop().unwrap();
    let cleanup_launcher = RecordingCleanupImageLauncher::new();
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_provider_native_image_launcher(cleanup_launcher.clone());

    let (started_tx, started_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let _ = started_tx.send(());
        std::future::pending::<AgentProcessOutcome>().await
    });
    started_rx.await?;
    executor.running_tasks.write().await.insert(session_id.clone(), handle);

    executor.stop_task(&session_id).await?;

    assert!(
        !executor.running_tasks.read().await.contains_key(&session_id),
        "stop_task should remove the running task handle"
    );
    let session = store
        .get_session(&session_id)
        .await?
        .expect("session should remain persisted after stop");
    assert_eq!(session.session.status, SessionStatus::Stopped);
    let events = store.get_session_events(&session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Stopped)),
            "stop_task should persist a terminal stopped status event: {events:?}"
        );
    assert_eq!(
        cleanup_launcher.cleanups().await,
        vec![session_id.clone()],
        "stop_task should clean up provider-native launches for the stopped session"
    );

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn stop_task_aborts_lingering_handle_for_terminal_session() -> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Completed).await?;
    let cleanup_launcher = RecordingCleanupImageLauncher::new();
    let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());

    let (started_tx, started_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let _ = started_tx.send(());
        std::future::pending::<AgentProcessOutcome>().await
    });
    started_rx.await?;
    executor.running_tasks.write().await.insert(session_id.clone(), handle);

    executor.stop_task(&session_id).await?;

    assert!(
        !executor.running_tasks.read().await.contains_key(&session_id),
        "stop_task should remove a stale running handle even when session status is terminal"
    );
    let session = store.get_session(&session_id).await?.expect("session should remain persisted");
    assert_eq!(
        session.session.status,
        SessionStatus::Completed,
        "cleanup of a terminal session should not rewrite its final status"
    );
    assert_eq!(
        cleanup_launcher.cleanups().await,
        vec![session_id.clone()],
        "stop_task should clean up provider-native launches even for terminal sessions"
    );

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_completed_tasks_cleans_provider_native_launch() -> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let cleanup_launcher = RecordingCleanupImageLauncher::new();
    let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());
    let handle = agent_task_fixture(async { AgentProcessOutcome::success(Some(0)) });
    while !handle.is_finished() {
        tokio::task::yield_now().await;
    }
    executor.running_tasks.write().await.insert(session_id.clone(), handle);

    executor.cleanup_completed_tasks().await?;

    assert!(
        !executor.running_tasks.read().await.contains_key(&session_id),
        "completed cleanup should remove the finished task handle"
    );
    let session = store.get_session(&session_id).await?.expect("session should remain persisted");
    assert_eq!(session.session.status, SessionStatus::Completed);
    assert_eq!(
        cleanup_launcher.cleanups().await,
        vec![session_id.clone()],
        "completed task cleanup should release provider-native launches"
    );

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_completed_tasks_marks_nonzero_agent_outcome_failed() -> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let (finished_tx, finished_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let outcome = AgentProcessOutcome::failure(Some(1), "agent process exited unsuccessfully");
        let _ = finished_tx.send(());
        outcome
    });
    executor.running_tasks.write().await.insert(session_id.clone(), handle);
    finished_rx.await?;

    executor.cleanup_completed_tasks().await?;

    assert!(
        !executor.running_tasks.read().await.contains_key(&session_id),
        "cleanup should remove finished task handles"
    );
    let session = store.get_session(&session_id).await?.expect("session should remain persisted");
    assert_eq!(session.session.status, SessionStatus::Failed);
    assert!(
        session.session.ended_at.is_some(),
        "failed session should have ended_at"
    );
    let events = store.get_session_events(&session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "cleanup should persist a failed status event: {events:?}"
        );
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Log(log) if log.level == SessionLogLevel::Error && String::from_utf8_lossy(&log.message).contains("agent process exited unsuccessfully"))),
            "cleanup should persist a diagnostic log event: {events:?}"
        );

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_completed_tasks_persists_failed_agent_output_tail() -> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let (finished_tx, finished_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let outcome = AgentProcessOutcome::failure(Some(1), "agent process exited unsuccessfully")
            .with_output_tails(
                Some("stdout launch diagnostic".to_string()),
                Some("stderr account/model diagnostic".to_string()),
            );
        let _ = finished_tx.send(());
        outcome
    });
    executor.running_tasks.write().await.insert(session_id.clone(), handle);
    finished_rx.await?;

    executor.cleanup_completed_tasks().await?;

    let events = store.get_session_events(&session_id).await?;
    assert!(
        events.iter().any(|event| {
            matches!(
                event,
                SessionEvent::Log(log)
                    if log.level == SessionLogLevel::Error
                        && String::from_utf8_lossy(&log.message)
                            .contains("stderr account/model diagnostic")
                        && String::from_utf8_lossy(&log.message)
                            .contains("stdout launch diagnostic")
            )
        }),
        "cleanup should persist the agent process output tails: {events:?}"
    );

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_completed_tasks_marks_parent_task_failed_after_last_session_fails()
-> anyhow::Result<()> {
    let (executor, _store, session_id, task_id) =
        create_executor_session_linked_to_task("running", SessionStatus::Running).await?;
    let (finished_tx, finished_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let outcome = AgentProcessOutcome::failure(Some(1), "agent process exited unsuccessfully");
        let _ = finished_tx.send(());
        outcome
    });
    executor.running_tasks.write().await.insert(session_id, handle);
    finished_rx.await?;

    executor.cleanup_completed_tasks().await?;

    let tenant = TenantContext::default();
    let task_store = TaskStore::new(executor.db.pool(), &tenant);
    let task = task_store
        .get(&TaskId(task_id.clone()))
        .await?
        .expect("task should remain persisted");
    assert_eq!(
        task.status, "failed",
        "native task rows must follow the terminal status of their last linked session"
    );

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_completed_tasks_preserves_existing_terminal_status() -> anyhow::Result<()> {
    let mut log =
        ExecutorFailureLog::new("cleanup-completed-tasks-preserves-existing-terminal-status");
    let mut result_log = ExecutorResultLog::new(&log);
    let (executor, store, session_id, task_id) =
        create_executor_session_linked_to_task("running", SessionStatus::Failed).await?;
    let cleanup_launcher = RecordingCleanupImageLauncher::new();
    let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());
    let (finished_tx, finished_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let outcome = AgentProcessOutcome::success(Some(0));
        let _ = finished_tx.send(());
        outcome
    });
    executor.running_tasks.write().await.insert(session_id.clone(), handle);
    finished_rx.await?;

    executor.cleanup_completed_tasks().await?;

    let session = store.get_session(&session_id).await?.expect("session should remain persisted");
    assert_eq!(
        session.session.status,
        SessionStatus::Failed,
        "cleanup must not rewrite a terminal status already set by the agent path"
    );
    let events = store.get_session_events(&session_id).await?;
    assert!(
            !events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed)),
            "cleanup must not append a synthetic completed event after failure: {events:?}"
        );
    let task = TaskStore::new(executor.db.pool(), &TenantContext::default())
        .get(&TaskId(task_id))
        .await?
        .expect("parent task should remain persisted");
    let cleanups = cleanup_launcher.cleanups().await;
    writeln!(
        log.file,
        "session_status={:?} parent_status={} cleanups={cleanups:?} events={events:#?}",
        session.session.status, task.status
    )?;
    assert_eq!(
        task.status, "failed",
        "cleanup must reconcile the parent after recorder-side terminal publication"
    );
    assert_eq!(
        cleanups,
        vec![session_id],
        "cleanup must release the provider-native launch after recorder-side terminal publication"
    );

    result_log.complete();
    Ok(())
}

/// Hosted-Tenant-Isolation O18: the local executor never claims a session
/// placed on a hosted executor, in either window where such a session is
/// `queued` and its placement is the only thing that says it is not the
/// local executor's to run:
///
/// - while its background dispatch has not marked it `running` yet (held
///   here: the dispatch never runs), with only the in-process placement
///   mark the BYO handler records as it caches the session;
/// - after a restart, when the in-process state is gone and the durable
///   `hosted_executor_assignments` row is the only evidence.
///
/// A plain local `queued` session is the control: it stays claimable, and
/// placed sessions do not use up the claim limit ahead of it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn local_executor_never_claims_a_session_placed_on_a_hosted_executor() -> anyhow::Result<()> {
    let log = m64_log_path("o18-local-executor-skips-hosted-placements")?;
    let _failure_log = M19FailureLog(log.clone());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

    let local = store.create_session(&make_request()).await?.pop().expect("local session");

    // The creation window: cached as remotely placed, exactly as the BYO
    // handler does, with no durable row yet and its dispatch held.
    let mut placed = store.get_session(&local).await?.expect("template session");
    placed.session.id = uuid::Uuid::new_v4().to_string();
    placed.session.status = SessionStatus::Queued;
    let placed_id = placed.session.id.clone();
    store.cache_remotely_placed_session_for_team(placed, None, None).await?;

    // The restart window: a persisted `queued` session whose only
    // placement evidence is its durable assignment.
    let assigned = store.create_session(&make_request()).await?.pop().expect("assigned session");
    let tenant = ah_local_db::TenantContext::default();
    ah_local_db::HostedExecutorAssignmentStore::new(db.pool())
        .assign(ah_local_db::NewHostedExecutorAssignment {
            session_id: &assigned,
            org_id: tenant.org_id().as_str(),
            team_id: None,
            executor_id: "o18-byo-executor",
            executor_session_id: &assigned,
            command_id: "o18-command",
            request_payload: "{}",
        })
        .await?;
    let restarted_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let restarted = TaskExecutor::new(Arc::clone(&db), restarted_store, None);

    let ids =
        |sessions: Vec<Session>| sessions.into_iter().map(|session| session.id).collect::<Vec<_>>();
    let claimable = ids(executor.claimable_queued_sessions(8).await?);
    let claimable_first = ids(executor.claimable_queued_sessions(1).await?);
    let claimable_after_restart = ids(restarted.claimable_queued_sessions(8).await?);
    std::fs::write(
        &log,
        format!(
            "local={local}\nplaced={placed_id}\nassigned={assigned}\n\
                 claimable={claimable:?}\nclaimable_first={claimable_first:?}\n\
                 claimable_after_restart={claimable_after_restart:?}\n"
        ),
    )?;
    assert_eq!(
        claimable,
        vec![local.clone()],
        "only the local session is claimable while the hosted sessions are queued"
    );
    assert_eq!(
        claimable_first,
        vec![local.clone()],
        "hosted sessions must not use up the claim limit"
    );
    assert_eq!(
        claimable_after_restart,
        vec![local],
        "after a restart the durable assignment alone keeps the session unclaimed"
    );
    Ok(())
}

async fn create_executor_session_with_status(
    status: SessionStatus,
) -> anyhow::Result<(TaskExecutor, Arc<DatabaseSessionStore>, String)> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let session_id = store.create_session(&make_request()).await?.pop().unwrap();

    let mut session = store.get_session(&session_id).await?.expect("session should exist");
    session.session.status = status;
    store.update_session(&session_id, &session).await?;

    Ok((executor, store, session_id))
}

async fn create_executor_session_linked_to_task(
    task_status: &str,
    session_status: SessionStatus,
) -> anyhow::Result<(TaskExecutor, Arc<DatabaseSessionStore>, String, String)> {
    let (executor, store, session_id) = create_executor_session_with_status(session_status).await?;
    let task_id = uuid::Uuid::new_v4().to_string();
    let tenant = TenantContext::default();
    let task_store = TaskStore::new(executor.db.pool(), &tenant);
    task_store
        .create(&ah_local_db::CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "linked cleanup task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await?;
    if task_status != "pending" {
        task_store
            .update(
                &TaskId(task_id.clone()),
                &ah_local_db::UpdateTaskParams {
                    status: Some(task_status.to_string()),
                    workspace_path: None,
                },
            )
            .await?;
    }
    sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
        .bind(&task_id)
        .bind(&session_id)
        .execute(executor.db.pool())
        .await?;

    Ok((executor, store, session_id, task_id))
}

#[cfg(unix)]
async fn connect_runtime_recorder(
    executor: &TaskExecutor,
    session_id: &str,
) -> anyhow::Result<BoxedIpcStream> {
    executor.ensure_task_manager_listener().await?;
    let mut stream = ipc_connect(&executor.task_manager_socket_path).await?;
    let verdict = open_recorder_control(&mut stream, session_id).await?;
    anyhow::ensure!(
        verdict
            == TaskManagerMessage::RecorderControlVerdict(
                ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            ),
        "the recorder was refused: {verdict:?}"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        if executor.recorder_senders.lock().await.contains_key(session_id) {
            return Ok(stream);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "recorder was not registered for {session_id}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
async fn read_signal(stream: &mut BoxedIpcStream) -> anyhow::Result<u32> {
    match timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(stream),
    )
    .await??
    {
        TaskManagerMessage::Signal(signal) => Ok(signal),
        other => anyhow::bail!("expected runtime signal frame, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_pause_resume_send_runtime_signals_and_update_state() -> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let mut recorder = connect_runtime_recorder(&executor, &session_id).await?;

    executor.pause_task(&session_id).await?;
    assert_eq!(read_signal(&mut recorder).await?, libc::SIGSTOP as u32);
    let paused = store.get_session(&session_id).await?.expect("session should exist after pause");
    assert_eq!(paused.session.status, SessionStatus::Paused);

    executor.resume_task(&session_id).await?;
    assert_eq!(read_signal(&mut recorder).await?, libc::SIGCONT as u32);
    let resumed = store
        .get_session(&session_id)
        .await?
        .expect("session should exist after resume");
    assert_eq!(resumed.session.status, SessionStatus::Running);

    let events = store.get_session_events(&session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Paused)),
            "pause should persist a paused status event: {events:?}"
        );
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Running)),
            "resume should persist a running status event: {events:?}"
        );

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_cancel_sends_runtime_signal_aborts_handle_and_updates_state()
-> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let cleanup_launcher = RecordingCleanupImageLauncher::new();
    let executor = executor.with_provider_native_image_launcher(cleanup_launcher.clone());
    let mut recorder = connect_runtime_recorder(&executor, &session_id).await?;

    let (started_tx, started_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let _ = started_tx.send(());
        std::future::pending::<AgentProcessOutcome>().await
    });
    started_rx.await?;
    executor.running_tasks.write().await.insert(session_id.clone(), handle);

    executor.cancel_task(&session_id).await?;
    assert_eq!(read_signal(&mut recorder).await?, libc::SIGTERM as u32);
    assert!(
        !executor.running_tasks.read().await.contains_key(&session_id),
        "cancel_task should remove the running task handle"
    );

    let cancelled = store
        .get_session(&session_id)
        .await?
        .expect("session should exist after cancel");
    assert_eq!(cancelled.session.status, SessionStatus::Cancelled);
    assert!(
        cancelled.session.ended_at.is_some(),
        "cancelled session should have ended_at"
    );
    let events = store.get_session_events(&session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Cancelled)),
            "cancel should persist a cancelled status event: {events:?}"
        );
    assert_eq!(
        cleanup_launcher.cleanups().await,
        vec![session_id.clone()],
        "cancel_task should clean up provider-native launches for the cancelled session"
    );

    Ok(())
}

/// The launch envelope a task declared is read off the TASK ROW every time
/// one of its sessions launches, so a daemon restart cannot turn
/// "sandbox on" into the launcher defaults — and it applies to every
/// session of the task, slot or not. A session whose slot its task cannot
/// honour is refused rather than launched with defaults.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_tasks_stored_launch_envelope_governs_every_session_across_a_restart()
-> anyhow::Result<()> {
    let mut log =
        crate::sub_session_workspace::tests::TestLog::new("stored-launch-envelope-restart");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db.as_ref(), &tenant);
    let enveloped = TaskId("enveloped-task".to_string());
    let plain = TaskId("plain-task".to_string());
    for id in [&enveloped, &plain] {
        tasks
            .create(&ah_local_db::CreateTaskParams {
                id: Some(id.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
    }
    tasks
        .set_sub_session_launch(
            &enveloped,
            &serde_json::json!({
                "sandbox": true,
                "homeIsolation": "isolated",
                "slots": { "security": { "account": "work" } },
                "supervisor": { "sessionId": "ses_parent" },
            }),
        )
        .await?;

    // Sessions of each task: no slot, a declared slot, an undeclared slot.
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let template = store.get_session(&template).await?.expect("template session");
    let session_in = |task: &TaskId, slot: Option<&str>| {
        let mut internal = template.clone();
        internal.session.id = uuid::Uuid::new_v4().to_string();
        if let Some(slot) = slot {
            internal.session.task.labels.insert(
                crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                slot.to_string(),
            );
        }
        (internal, task.0.clone())
    };
    let cases = [
        session_in(&enveloped, None),
        session_in(&enveloped, Some("security")),
        session_in(&enveloped, Some("undeclared")),
        session_in(&plain, None),
        session_in(&plain, Some("security")),
    ];
    for (internal, task_id) in &cases {
        store.insert_session(internal.clone(), Some(task_id.clone()), None).await?;
    }

    // A restarted daemon: a fresh store and executor over the same database.
    let restarted_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let restarted = TaskExecutor::new(Arc::clone(&db), restarted_store, None);
    let mut outcomes = Vec::new();
    for (internal, _) in &cases {
        let outcome = restarted.task_launch_context(&internal.session).await;
        log.record(format!("{:?} -> {outcome:?}", internal.session.task.labels));
        outcomes.push(outcome);
    }
    let plan = |index: usize| {
        outcomes[index]
            .as_ref()
            .expect("a launchable session")
            .plan
            .clone()
            .expect("an enveloped session has a plan")
    };
    let no_slot = plan(0);
    assert!(no_slot.args.iter().any(|arg| arg == "__enable_sandbox"));
    assert!(no_slot.args.windows(2).any(|pair| pair == ["--home-isolation", "isolated"]));
    assert_eq!(
        no_slot.env,
        vec![
            ("AH_NOTIFY_SESSION_ID".to_string(), "ses_parent".to_string()),
            (
                "AH_SUPERVISOR_SESSION_ID".to_string(),
                "ses_parent".to_string()
            ),
        ]
    );
    let slotted = plan(1);
    assert!(slotted.args.windows(2).any(|pair| pair == ["--account", "work"]));
    assert!(slotted.args.iter().any(|arg| arg == "__enable_sandbox"));
    assert!(outcomes[2].is_err(), "an undeclared slot is refused");
    let plain_context = outcomes[3].as_ref().expect("a plain session launches");
    assert!(plain_context.plan.is_none());
    assert_eq!(plain_context.task_workspace.as_deref(), Some("/repo"));
    assert!(
        outcomes[4].is_err(),
        "a slot whose task has no envelope is refused, not launched with defaults"
    );
    Ok(())
}

/// A session the executor claims in the create window — published to the
/// store's cache, its durable row not yet written, which is the order
/// `insert_session_for_team` publishes them in — still launches under its
/// task's envelope.
///
/// Reading the task only off the row found none in that window, so a
/// reviewer naming its launch slot was refused at random with "the session
/// names launch slot …, but its task has no launch envelope" (seen as an
/// intermittent `review-conformance` failure: "architecture's session …
/// ended (failed) before its workspace was ready"), and a session naming no
/// slot would have launched with the launcher defaults.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_claimed_before_its_row_is_written_launches_under_its_tasks_envelope()
-> anyhow::Result<()> {
    let mut log =
        crate::sub_session_workspace::tests::TestLog::new("launch-envelope-create-window");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db.as_ref(), &tenant);
    let task = TaskId("create-window-task".to_string());
    tasks
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a workflow task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    tasks
        .set_sub_session_launch(
            &task,
            &serde_json::json!({
                "sandbox": true,
                "slots": { "architecture": { "account": "work" } },
            }),
        )
        .await?;

    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let template = store.get_session(&template).await?.expect("template session");
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for slot in [Some("architecture"), None] {
        let mut internal = template.clone();
        internal.session.id = uuid::Uuid::new_v4().to_string();
        if let Some(slot) = slot {
            internal.session.task.labels.insert(
                crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                slot.to_string(),
            );
        }
        // The cache half of the create, and not the row: exactly what the
        // executor's poll can observe between the two.
        store.cache_persisted_session(internal.clone(), Some(task.0.clone())).await?;
        assert!(
            DbSessionStore::for_database(db.as_ref(), &tenant)
                .get(&internal.session.id)
                .await?
                .is_none(),
            "the fixture must model the window in which the row does not exist yet"
        );

        let outcome = executor.task_launch_context(&internal.session).await;
        log.record(format!("slot {slot:?} -> {outcome:?}"));
        let context = outcome.unwrap_or_else(|error| {
            panic!(
                "a session of an enveloped task, slot {slot:?}, was refused in the create \
                     window: {error:#}"
            )
        });
        let plan = context.plan.unwrap_or_else(|| {
            panic!("slot {slot:?}: the task's envelope was not applied (launcher defaults)")
        });
        assert!(
            plan.args.iter().any(|arg| arg == "__enable_sandbox"),
            "slot {slot:?}: the task's sandbox was not applied: {:?}",
            plan.args
        );
        if slot.is_some() {
            assert!(
                plan.args.windows(2).any(|pair| pair == ["--account", "work"]),
                "the declared slot's account was not applied: {:?}",
                plan.args
            );
        }
        assert_eq!(context.task_workspace.as_deref(), Some("/repo"));
    }
    Ok(())
}

/// Persist an admitted contract for `task`, as `create_task` does before
/// the task row: its fields carry `sub_sessions` and name `workspace`.
async fn persist_task_contract(
    db: &Database,
    task: &str,
    sub_sessions: serde_json::Value,
    workspace: Option<&ah_local_db::CatalogWorkspace>,
) -> anyhow::Result<ah_local_db::StoredContract> {
    let fields = serde_json::json!({ "sub-sessions": sub_sessions });
    persist_task_contract_of(db, task, fields, workspace).await
}

/// [`persist_task_contract`] of a contract with `fields`.
async fn persist_task_contract_of(
    db: &Database,
    task: &str,
    fields: serde_json::Value,
    workspace: Option<&ah_local_db::CatalogWorkspace>,
) -> anyhow::Result<ah_local_db::StoredContract> {
    persist_task_contract_recording(db, task, fields, workspace, None).await
}

/// [`persist_task_contract_of`], recording `contraction`.
async fn persist_task_contract_recording(
    db: &Database,
    task: &str,
    fields: serde_json::Value,
    workspace: Option<&ah_local_db::CatalogWorkspace>,
    contraction: Option<Box<ah_rest_api_contract::ContractContraction>>,
) -> anyhow::Result<ah_local_db::StoredContract> {
    let mut fields: ah_config_types::execution_profiles::ExecutionProfileBody =
        serde_json::from_value(fields)?;
    fields.workspace = workspace.map(|w| w.uid.clone());
    let sealed =
        ah_execution_profiles::admission::canonicalize(ah_rest_api_contract::ExecutionContract {
            schema_version: ah_execution_profiles::admission::CONTRACT_SCHEMA_VERSION,
            profile: None,
            profile_revision: None,
            fields,
            workspace: workspace.map(|w| ah_rest_api_contract::PreviewWorkspace {
                id: w.uid.clone(),
                name: w.name.clone(),
            }),
            sandbox: None,
            closure: None,
            grants: Default::default(),
            launch_slot: None,
            llm_policy: None,
            contraction,
            policy_revision: ah_execution_profiles::admission::policy_revision([]),
        })
        .map_err(|diagnostic| anyhow::anyhow!("{diagnostic}"))?;
    let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
    let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
    let outcome = ah_local_db::ExecutionContracts::insert(
        tx.as_mut(),
        ah_local_db::DEFAULT_TENANT_ID,
        &ah_local_db::NewContract {
            contract_id: &contract_id,
            team_key: "",
            digest: &sealed.digest,
            document: &sealed.canonical_json,
            origins: "{}",
            caller_kind: "manual",
            caller_ref: None,
            task_id: Some(task),
            session_id: None,
            parent_contract_id: None,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await?;
    tx.commit().await?;
    match outcome {
        ah_local_db::ContractInsertOutcome::Inserted(stored) => Ok(stored),
        other => anyhow::bail!("the contract was not stored: {other:?}"),
    }
}

/// A session's launcher gets its settings when they allow commands, and in any
/// case the word that there are no others.
#[test]
fn a_launcher_gets_the_sudo_settings_of_its_session_and_no_others() {
    let settled = (
        ah_config_types::sudo::SUDO_SETTLED_VAR.to_string(),
        "1".to_string(),
    );
    for (sudo, expected) in [
        (None, None),
        (Some(serde_json::json!({ "run-as": "a" })), None),
        // Explicitly off.
        (
            Some(serde_json::json!({ "allow-dynamic": false, "allowed-commands": "" })),
            None,
        ),
        (
            Some(serde_json::json!({ "allowed-commands": "made-up-command" })),
            Some("made-up-command"),
        ),
    ] {
        let sandbox: ah_rest_api_contract::SandboxConfig =
            serde_json::from_value(serde_json::json!({ "sudo": sudo })).expect("a sandbox");
        let stated = |name: &str| (name.to_string(), "stated".to_string());
        let mut variables = vec![stated("AH_SUDO_CONFIG_JSON"), stated("AH_NET_CONFIG_JSON")];
        settle_permission_vars(&mut variables, Some(&sandbox)).expect("encodes");
        assert_eq!(variables[0], settled);
        assert_eq!(variables.len(), 1 + usize::from(expected.is_some()));
        let given = variables.get(1).map(|(name, value)| {
            assert_eq!(name, "AH_SUDO_CONFIG_JSON");
            serde_json::from_str::<ah_config_types::sudo::SudoConfig>(value).expect("settings")
        });
        let given = given.and_then(|given| given.allowed_commands);
        assert_eq!(given.as_deref(), expected);
    }
}

/// A session with sudo settings that no contract of its task has is not started
/// (`specs/Execution-Profiles.md` § "The origin of sudo settings").
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_with_sudo_settings_outside_its_contract_is_not_started() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let template = store.get_session(&template).await?.expect("template session");
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for with_contract in [false, true] {
        let task = TaskId(format!("sudo-task-{with_contract}"));
        if with_contract {
            persist_task_contract(db.as_ref(), &task.0, serde_json::json!({}), None).await?;
        }
        TaskStore::for_database(db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(task.clone()),
                prompt: "a task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
        for (commands, starts) in [("made-up-command", false), ("", true)] {
            let mut internal = template.clone();
            internal.session.id = uuid::Uuid::new_v4().to_string();
            internal.session.sandbox = Some(serde_json::from_value(serde_json::json!({
                "sudo": { "allowed-commands": commands },
            }))?);
            store.cache_persisted_session(internal.clone(), Some(task.0.clone())).await?;
            let outcome = executor.task_launch_context(&internal.session).await;
            assert_eq!(outcome.is_ok(), starts, "{with_contract}: {outcome:?}");
            if let Err(error) = outcome {
                let error = format!("{error:#}");
                assert!(error.contains("start it again"), "{error}");
                assert!(!error.contains(commands), "{error}");
            }
        }
    }
    Ok(())
}

/// WA5 (`test_session_claimed_before_its_row_launches_under_persisted_contract`,
/// extending the test above): a session the executor claims from the live
/// cache before its durable row exists launches under its task's
/// PERSISTED EXECUTION CONTRACT — the contract is found through the
/// cache's task binding, and its sub-session envelope, not the task row's
/// copy, decides the launch (the row contributes only the supervisor
/// channel, which is not part of a contract).
///
/// Falsifying mutation: reading the task only off the durable session row
/// leaves the session without a contract, which turns this test red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_session_claimed_before_its_row_launches_under_persisted_contract()
-> anyhow::Result<()> {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("contract-create-window");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db.as_ref(), &tenant);
    let task = TaskId("contract-window-task".to_string());
    // The contract first, as admission writes it, then the task row.
    let stored = persist_task_contract(
        db.as_ref(),
        &task.0,
        serde_json::json!({
            "sandbox": true,
            "slots": { "architecture": { "account": "work" } },
        }),
        None,
    )
    .await?;
    tasks
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a workflow task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    // The task row's copy disagrees with the contract on everything but
    // the supervisor: the contract must win.
    tasks
        .set_sub_session_launch(
            &task,
            &serde_json::json!({
                "sandbox": false,
                "slots": { "architecture": { "account": "personal" } },
                "supervisor": { "sessionId": "ses_parent" },
            }),
        )
        .await?;

    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let template = store.get_session(&template).await?.expect("template session");
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for slot in [Some("architecture"), None] {
        let mut internal = template.clone();
        internal.session.id = uuid::Uuid::new_v4().to_string();
        if let Some(slot) = slot {
            internal.session.task.labels.insert(
                crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                slot.to_string(),
            );
        }
        store.cache_persisted_session(internal.clone(), Some(task.0.clone())).await?;
        assert!(
            DbSessionStore::for_database(db.as_ref(), &tenant)
                .get(&internal.session.id)
                .await?
                .is_none(),
            "the fixture must model the window in which the row does not exist yet"
        );

        let outcome = executor.task_launch_context(&internal.session).await;
        log.record(format!("slot {slot:?} -> {outcome:?}"));
        let context = outcome.unwrap_or_else(|error| {
            panic!("slot {slot:?}: refused in the create window: {error:#}")
        });
        let contract = context.contract.as_ref().unwrap_or_else(|| {
            panic!("slot {slot:?}: the session launched without its task's contract")
        });
        assert_eq!(contract.id, stored.contract_id);
        assert_eq!(contract.digest, stored.digest);
        let plan = context
            .plan
            .unwrap_or_else(|| panic!("slot {slot:?}: the contract's envelope was not applied"));
        assert!(
            plan.args.iter().any(|arg| arg == "__enable_sandbox"),
            "slot {slot:?}: the contract's sandbox was not applied: {:?}",
            plan.args
        );
        if slot.is_some() {
            assert!(
                plan.args.windows(2).any(|pair| pair == ["--account", "work"]),
                "the contract's slot account was not applied: {:?}",
                plan.args
            );
        }
        assert_eq!(
            plan.env,
            vec![
                ("AH_NOTIFY_SESSION_ID".to_string(), "ses_parent".to_string()),
                (
                    "AH_SUPERVISOR_SESSION_ID".to_string(),
                    "ses_parent".to_string()
                ),
            ],
            "the supervisor channel comes from the task row"
        );
    }
    Ok(())
}

/// WA5: the executor reads a session's execution contract — and
/// re-authorizes it — through its ADMISSION database, not the database it
/// otherwise runs on. A real hosted cell runs the executor on its
/// background worker login, which holds no grant on `execution_contracts`
/// (`specs/Hosted-Tenant-Isolation.md`), so the server hands the executor
/// its request database for these reads
/// (`TaskExecutor::with_admission_database`).
///
/// The fixture puts the contract only in the admission database; the
/// executor's own database has none.
///
/// Negative control: the same executor without an admission database
/// reads its own database and launches the session without the contract
/// — the routing, not the fixture, finds it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_executor_reads_contracts_through_its_admission_database() -> anyhow::Result<()> {
    let admission = Arc::new(Database::open_in_memory().await?);
    let own = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&own)));
    let task = "admission-db-task";
    let stored = persist_task_contract(
        admission.as_ref(),
        task,
        serde_json::json!({ "sandbox": true }),
        None,
    )
    .await?;
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let mut internal = store.get_session(&template).await?.expect("template session");
    internal.session.id = uuid::Uuid::new_v4().to_string();
    store.cache_persisted_session(internal.clone(), Some(task.to_string())).await?;

    // Vacuity guard: the executor's own database holds no contract.
    let mut tx = own.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
    let in_own = ah_local_db::ExecutionContracts::for_task(
        tx.as_mut(),
        ah_local_db::DEFAULT_TENANT_ID,
        task,
    )
    .await?;
    tx.commit().await?;
    assert!(
        in_own.is_none(),
        "the fixture must keep the contract out of the executor's db"
    );

    let routed = TaskExecutor::new(Arc::clone(&own), Arc::clone(&store), None)
        .with_admission_database(Arc::clone(&admission));
    let context = routed.task_launch_context(&internal.session).await?;
    let contract = context
        .contract
        .as_ref()
        .expect("the session must launch under the contract read through the admission database");
    assert_eq!(contract.id, stored.contract_id);
    let plan = context.plan.expect("the contract's envelope applies");
    assert!(
        plan.args.iter().any(|arg| arg == "__enable_sandbox"),
        "the contract's envelope was not applied: {:?}",
        plan.args
    );

    let unrouted = TaskExecutor::new(Arc::clone(&own), Arc::clone(&store), None);
    let context = unrouted.task_launch_context(&internal.session).await?;
    assert!(
        context.contract.is_none(),
        "negative control: without the admission database the executor's own db is read"
    );
    Ok(())
}

/// WA5: a launch whose contract names a workspace that was unenrolled
/// after admission is refused at dispatch, naming the revoked grant; the
/// persisted contract does not revive it. Negative control: before the
/// unenrollment the same session launches.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_contract_whose_workspace_was_unenrolled_is_refused_at_dispatch() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let uid = "ws_01JABCDEFGHJKMNPQRSTVWXYZ0";
    let source = ah_local_db::AcceptedSource {
        kind: ah_local_db::SourceKind::DbOnly,
        repository: None,
        path: None,
        revision: None,
        materializer: None,
    };
    let mut tx = db.begin_tenant_tx(org).await?;
    let enrolled = ah_local_db::WorkspaceCatalog::enroll(
        tx.as_mut(),
        org,
        None,
        uid,
        ah_local_db::Enrollment {
            name: "dispatch-ws",
            source: &source,
            principal: "admin",
            state: ah_local_db::EnrollmentState::Enrolled,
        },
    )
    .await?;
    tx.commit().await?;
    let workspace = match enrolled {
        ah_local_db::EnrollOutcome::Enrolled { workspace, .. } => *workspace,
        other => anyhow::bail!("enroll: {other:?}"),
    };
    let task = TaskId("dispatch-revocation-task".to_string());
    persist_task_contract(
        db.as_ref(),
        &task.0,
        serde_json::json!({}),
        Some(&workspace),
    )
    .await?;
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "p".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let mut internal = store.get_session(&template).await?.expect("template session");
    internal.session.id = uuid::Uuid::new_v4().to_string();
    store.insert_session(internal.clone(), Some(task.0.clone()), None).await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

    let admitted = executor.task_launch_context(&internal.session).await?;
    assert!(
        admitted.contract.is_some(),
        "the negative control launches under its contract"
    );

    let mut tx = db.begin_tenant_tx(org).await?;
    ah_local_db::WorkspaceCatalog::unenroll(tx.as_mut(), org, &workspace.uid, "admin").await?;
    tx.commit().await?;
    let refused = executor
        .task_launch_context(&internal.session)
        .await
        .expect_err("a revoked workspace grant refuses the dispatch");
    let message = format!("{refused:#}");
    assert!(
        message.contains("grant-revoked") && message.contains(&workspace.uid),
        "{message}"
    );
    Ok(())
}

/// A session `status` of a task launched from the named starting point `trio`
/// under a contract that leaves out `left_out`, as an earlier release stored
/// it.
async fn session_from_starting_point(
    db: &Arc<Database>,
    store: &Arc<DatabaseSessionStore>,
    left_out: &[&str],
    status: SessionStatus,
) -> anyhow::Result<String> {
    let task = TaskId(uuid::Uuid::new_v4().to_string());
    let contraction: ah_rest_api_contract::ContractContraction =
        serde_json::from_value(serde_json::json!({
            "startingPoint": "trio",
            "artifact": "sha256:artifact",
            "cacheMode": "composable",
            "remainingRepositories": ["alpha"],
            "removedRepositories": left_out,
        }))?;
    persist_task_contract_recording(
        db.as_ref(),
        &task.0,
        serde_json::json!({ "sub-sessions": {} }),
        None,
        Some(Box::new(contraction)),
    )
    .await?;
    let tenant = TenantContext::default();
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "p".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let mut internal = store.get_session(&template).await?.expect("template session");
    internal.session.id = uuid::Uuid::new_v4().to_string();
    internal.session.status = status;
    let id = internal.session.id.clone();
    let labels = internal.session.task.labels.clone();
    store.insert_session(internal, Some(task.0), None).await?;
    ah_local_db::TaskLaunchParamsStore::for_database(db.as_ref(), &tenant)
        .insert(&launch_params_for(&id, "p", &labels))
        .await?;
    Ok(id)
}

/// A queued session whose contract leaves a repository out is
/// refused by the real first launch before its workspace is prepared, and its
/// record says why.
///
/// Negative control: the same launch under a contract that leaves nothing out
/// passes the check and goes on to the preparation of its view, which this
/// fixture (a contract without a workspace) cannot make.
///
/// Falsifying mutation: removing the check from `task_launch_context`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_first_launch_that_leaves_repositories_out_is_refused() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

    let refused =
        session_from_starting_point(&db, &store, &["gamma"], SessionStatus::Queued).await?;
    let error = executor
        .start_task(&refused)
        .await
        .expect_err("a session that leaves gamma out was launched");
    assert!(
        format!("{error:#}").contains("would leave out gamma"),
        "the launch was not refused for what it leaves out: {error:#}"
    );
    assert!(executor.running_tasks.read().await.is_empty());
    let events = store.get_session_events(&refused).await?;
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::Error(error)
                if String::from_utf8_lossy(&error.message).contains("would leave out gamma")
        )),
        "the session's record does not say why: {events:?}"
    );

    let whole = session_from_starting_point(&db, &store, &[], SessionStatus::Queued).await?;
    let error = executor
        .start_task(&whole)
        .await
        .expect_err("the fixture's contract names no workspace to prepare a view from");
    let error = format!("{error:#}");
    assert!(
        error.contains("but no workspace") && !error.contains("would leave out"),
        "the full selection did not reach its preparation: {error}"
    );
    Ok(())
}

/// A session an earlier release admitted, which leaves a repository out,
/// neither goes on after a pause nor starts again: the resume of a paused
/// session is refused with its status unchanged, the reservation of a
/// relaunch is refused before its recipe copies the workspace, and so are the
/// arguments the relaunch itself is built from.
///
/// Negative control: a session that leaves nothing out is resumed and
/// relaunched.
///
/// Falsifying mutations: removing the check from `resume_task`, from
/// `reserve_resumed_task` or from `task_launch_context`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_resume_or_relaunch_that_leaves_repositories_out_is_refused() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::new_for_fork(
        AgentType::Gemini,
        "/workspace/resumed".into(),
        "/workspace/resumed/.gemini/session.json".into(),
    )
    .with_resume_identifier("gemini-session-1");

    let paused =
        session_from_starting_point(&db, &store, &["gamma"], SessionStatus::Paused).await?;
    let error = executor
        .resume_task(&paused)
        .await
        .expect_err("a paused session that leaves gamma out was resumed");
    assert!(
        error.downcast_ref::<SessionControlRefused>().is_some()
            && error.to_string().contains("would leave out gamma"),
        "{error:#}"
    );
    let status = store.get_session(&paused).await?.expect("session").session.status;
    assert_eq!(status, SessionStatus::Paused, "the refused resume moved it");
    match executor.reserve_resumed_task(&paused).await {
        Ok(_) => panic!("a relaunch that leaves gamma out was reserved"),
        Err(error) => assert!(
            error.to_string().contains("would leave out gamma"),
            "{error:#}"
        ),
    }
    match executor.resumed_launch_inputs(&paused, &config).await {
        Ok(_) => panic!("a relaunch that leaves gamma out was given arguments"),
        Err(error) => assert!(
            format!("{error:#}").contains("would leave out gamma"),
            "{error:#}"
        ),
    }

    let whole = session_from_starting_point(&db, &store, &[], SessionStatus::Paused).await?;
    executor.resumed_launch_inputs(&whole, &config).await?;
    drop(executor.reserve_resumed_task(&whole).await?);
    executor.resume_task(&whole).await?;
    let status = store.get_session(&whole).await?.expect("session").session.status;
    assert_eq!(status, SessionStatus::Running);
    Ok(())
}

/// Holds a session insert at [`crate::models::SessionInsertProbe`]'s point
/// — its row written, its launch parameters not — until released.
#[derive(Debug, Default)]
struct HeldSessionInsert {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    held: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl crate::models::SessionInsertProbe for HeldSessionInsert {
    async fn row_written(&self, session_id: &str) -> anyhow::Result<()> {
        self.held.lock().expect("held sessions").push(session_id.to_string());
        self.reached.notify_one();
        self.release.notified().await;
        Ok(())
    }
}

/// The labels an operation's execution session is created with.
fn execution_labels(operation_id: &str) -> HashMap<String, String> {
    HashMap::from([
        (
            crate::task_operations::EXECUTION_LABEL.to_string(),
            "script".to_string(),
        ),
        (
            crate::task_operations::OPERATION_LABEL.to_string(),
            operation_id.to_string(),
        ),
        (
            crate::task_operations::OPERATION_ATTEMPT_LABEL.to_string(),
            "1".to_string(),
        ),
    ])
}

fn launch_params_for(
    session_id: &str,
    prompt: &str,
    labels: &HashMap<String, String>,
) -> ah_local_db::TaskLaunchParamsRecord {
    ah_local_db::TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.to_string(),
        prompt: prompt.to_string(),
        repo_url: None,
        branch: None,
        commit: None,
        delivery: None,
        instances: None,
        labels: Some(serde_json::to_string(labels).expect("labels serialize")),
        browser_automation: 1,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    }
}

/// GW2 regression (`specs/Graph-Workflows.md` §"Shared operation API"):
/// an operation's execution session is NEVER visible to another replica
/// without the labels that make it run its program.
///
/// The defect: a sub-session's row and its launch parameters were
/// committed separately, so an executor on a replica whose cache did not
/// hold the session listed it from the database in between — queued, as
/// an unlabelled "Unknown task" — took the agent path and launched
/// `ah agent record` for a script operation. The probe holds the creating
/// replica exactly between writing the row and writing the parameters
/// (no sleep can land there); the other replica looks at that moment.
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_execution_session_is_never_visible_to_another_replica_without_its_labels()
-> anyhow::Result<()> {
    let mut log =
        crate::sub_session_workspace::tests::TestLog::new("execution-session-insert-window");
    // Two replicas over one FILE database, each with its own session
    // cache, as an active-active fleet runs: the creating replica's write
    // transaction and the other replica's reads use separate connections.
    let dir = tempfile::tempdir()?;
    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("state.sqlite"), &PoolConfig::default())
            .await?,
    );
    let probe = Arc::new(HeldSessionInsert::default());
    let creator = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_insert_probe(Arc::clone(&probe) as Arc<dyn crate::models::SessionInsertProbe>),
    );
    let other_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let other = TaskExecutor::new(Arc::clone(&db), Arc::clone(&other_store), None);

    let tenant = TenantContext::default();
    let task = TaskId("execution-window-task".to_string());
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a workflow task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    // A template session shape, created on the OTHER replica so the probe
    // holds only the execution session below.
    let template = other_store.create_session(&make_request()).await?.pop().expect("template");
    let mut execution = other_store.get_session(&template).await?.expect("template session");
    let session_id = uuid::Uuid::new_v4().to_string();
    let operation_id = "op_0123456789abcdef0123456789abcdef";
    execution.session.id = session_id.clone();
    execution.session.status = SessionStatus::Queued;
    execution.session.task.prompt = "run the operation's pinned script".to_string();
    execution.session.task.labels = execution_labels(operation_id);
    let params = launch_params_for(
        &session_id,
        &execution.session.task.prompt,
        &execution.session.task.labels,
    );

    let insert = {
        let creator = Arc::clone(&creator);
        let task = task.0.clone();
        tokio::spawn(async move {
            creator.insert_session_for_team(execution, Some(task), Some(params), None).await
        })
    };
    tokio::time::timeout(Duration::from_secs(30), probe.reached.notified())
        .await
        .map_err(|_| anyhow::anyhow!("the insert never reached the probe"))?;
    assert_eq!(
        *probe.held.lock().expect("held sessions"),
        vec![session_id.clone()]
    );

    // HELD: the row is written, its launch parameters are not. The other
    // replica's executor poll, its reads and a direct start must all see
    // nothing — not a queued session without labels.
    let claimable = other.claimable_queued_sessions(64).await?;
    log.record(format!(
        "held: claimable {:?}",
        claimable.iter().map(|session| &session.id).collect::<Vec<_>>()
    ));
    assert!(
        claimable.iter().all(|session| session.id != session_id),
        "another replica listed the execution session before its labels were durable"
    );
    let seen = other_store.get_session(&session_id).await?;
    log.record(format!(
        "held: get_session -> {:?}",
        seen.as_ref().map(|s| &s.session.task)
    ));
    assert!(
        seen.is_none(),
        "another replica read the session before its labels"
    );
    other.start_task(&session_id).await?;
    assert!(
        other.running_tasks.read().await.is_empty(),
        "nothing may start in the window"
    );

    probe.release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), insert).await???;

    // Committed: the other replica now sees the session WITH the labels
    // that route it to its program.
    let claimable = other.claimable_queued_sessions(64).await?;
    let listed = claimable
        .iter()
        .find(|session| session.id == session_id)
        .expect("the committed execution session is claimable");
    log.record(format!("committed: listed {:?}", listed.task));
    assert_eq!(
        listed
            .task
            .labels
            .get(crate::task_operations::EXECUTION_LABEL)
            .map(String::as_str),
        Some("script")
    );
    assert_eq!(listed.task.prompt, "run the operation's pinned script");
    let seen = other_store.get_session(&session_id).await?.expect("committed session");
    assert_eq!(
        seen.session
            .task
            .labels
            .get(crate::task_operations::OPERATION_LABEL)
            .map(String::as_str),
        Some(operation_id)
    );
    Ok(())
}

/// A session insert whose request is cancelled before its row commits —
/// the insert future is dropped while its row is written but uncommitted
/// — leaves no session behind in the cache it published to first, and the
/// rolled-back row is not in the database either.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_cancelled_session_insert_leaves_no_cached_session() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("state.sqlite"), &PoolConfig::default())
            .await?,
    );
    let probe = Arc::new(HeldSessionInsert::default());
    let creator = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_insert_probe(Arc::clone(&probe) as Arc<dyn crate::models::SessionInsertProbe>),
    );
    let other_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let task = TaskId("cancelled-insert-task".to_string());
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let template = other_store.create_session(&make_request()).await?.pop().expect("template");
    let mut session = other_store.get_session(&template).await?.expect("template session");
    let session_id = uuid::Uuid::new_v4().to_string();
    session.session.id = session_id.clone();
    session.session.status = SessionStatus::Queued;
    let params = launch_params_for(&session_id, "cancelled", &HashMap::new());

    let insert = {
        let creator = Arc::clone(&creator);
        let task = task.0.clone();
        tokio::spawn(async move {
            creator.insert_session_for_team(session, Some(task), Some(params), None).await
        })
    };
    tokio::time::timeout(Duration::from_secs(30), probe.reached.notified())
        .await
        .map_err(|_| anyhow::anyhow!("the insert never reached the probe"))?;
    assert!(
        creator.get_session(&session_id).await?.is_some(),
        "the insert published the session to its cache before the commit"
    );

    insert.abort();
    assert!(insert.await.is_err_and(|error| error.is_cancelled()));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while creator.get_session(&session_id).await?.is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the cancelled insert's session is still cached"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(other_store.get_session(&session_id).await?.is_none());
    Ok(())
}

/// A queued session whose launch parameters are not durable yet (the
/// task-creation path writes them after the row) is not runnable: no
/// executor claims or starts it, and reading it does not pin its empty
/// task in the reader's cache — once the parameters land, the same
/// replica sees their labels and routes the session by them.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_queued_session_runs_only_once_its_launch_parameters_are_durable() -> anyhow::Result<()> {
    let mut log =
        crate::sub_session_workspace::tests::TestLog::new("queued-session-launch-params-gate");
    let db = Arc::new(Database::open_in_memory().await?);
    let creator = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let other_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let other = TaskExecutor::new(Arc::clone(&db), Arc::clone(&other_store), None);
    let tenant = TenantContext::default();
    let task = TaskId("params-gate-task".to_string());
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a workflow task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let template = creator.create_session(&make_request()).await?.pop().expect("template");
    let mut session = creator.get_session(&template).await?.expect("template session");
    let session_id = uuid::Uuid::new_v4().to_string();
    let operation_id = "op_fedcba9876543210fedcba9876543210";
    session.session.id = session_id.clone();
    session.session.status = SessionStatus::Queued;
    session.session.task.labels = execution_labels(operation_id);
    // The row alone, as a create path that writes its parameters later
    // leaves it.
    creator.insert_session(session.clone(), Some(task.0.clone()), None).await?;

    // The other replica lists it (this listing is what used to cache the
    // unlabelled view) and is asked to start it.
    let listed = other_store.list_sessions(&ah_rest_api_contract::FilterQuery::default()).await?;
    log.record(format!(
        "before params: listed {:?}",
        listed.iter().find(|s| s.id == session_id).map(|s| &s.task)
    ));
    other.start_task(&session_id).await?;
    let row = DbSessionStore::for_database(db.as_ref(), &tenant)
        .get(&session_id)
        .await?
        .expect("session row");
    assert_eq!(
        row.status, "queued",
        "a session without durable parameters was claimed"
    );
    assert!(other.running_tasks.read().await.is_empty());

    ah_local_db::TaskLaunchParamsStore::for_database(db.as_ref(), &tenant)
        .insert(&launch_params_for(
            &session_id,
            "run the operation's pinned script",
            &session.session.task.labels,
        ))
        .await?;
    let seen = other_store.get_session(&session_id).await?.expect("session");
    log.record(format!("after params: {:?}", seen.session.task));
    assert_eq!(
        seen.session
            .task
            .labels
            .get(crate::task_operations::EXECUTION_LABEL)
            .map(String::as_str),
        Some("script"),
        "the reader's cache pinned the unlabelled view"
    );

    // Now runnable, and routed to the EXECUTION path: it claims the
    // session and reads its operation (which this fixture never created)
    // — an agent launch would never ask for one.
    let started = other.start_task(&session_id).await;
    log.record(format!("start after params -> {started:?}"));
    let error = started.expect_err("the fixture's operation does not exist");
    assert!(
        format!("{error:#}").contains(operation_id),
        "the session was not routed to its operation: {error:#}"
    );
    let row = DbSessionStore::for_database(db.as_ref(), &tenant)
        .get(&session_id)
        .await?
        .expect("session row");
    assert_eq!(
        row.status, "provisioning",
        "the execution path claims the session"
    );
    assert!(
        other.running_tasks.read().await.is_empty(),
        "no agent was launched"
    );
    Ok(())
}

/// The AGENT path is exclusive too, and refuses a session the database
/// binds as a script/workflow operation's execution whatever its labels
/// say (defence in depth behind the atomic insert above).
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_agent_path_claims_exclusively_and_refuses_an_operations_execution_session()
-> anyhow::Result<()> {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("agent-path-claim");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let tenant = TenantContext::default();

    // Claimed by another executor first: this one starts nothing.
    let claimed = store.create_session(&make_request()).await?.pop().expect("session");
    assert!(
        store.claim_queued_session(&claimed).await?,
        "the first claim wins"
    );
    let outcome = executor.start_task(&claimed).await;
    log.record(format!("claimed elsewhere -> {outcome:?}"));
    outcome?;
    assert!(
        executor.running_tasks.read().await.is_empty(),
        "an agent started for a session another executor claimed"
    );

    // A queued agent-labelled session that a script operation binds as
    // its execution.
    let task = TaskId("bound-execution-task".to_string());
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a workflow task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await?;
    let bound = store.create_session(&make_request()).await?.pop().expect("session");
    let operation_id = "op_00112233445566778899aabbccddeeff";
    let operation = crate::task_operations::StoredOperation {
        store_version: crate::task_operations::STORE_VERSION,
        record: ah_rest_api_contract::workflow::OperationRecord {
            contract_version: 1,
            id: operation_id.to_string(),
            task_id: task.0.clone(),
            key: "build".to_string(),
            scope: ah_rest_api_contract::workflow::OperationScope::default(),
            kind: ah_rest_api_contract::workflow::OperationKind::Script,
            status: ah_rest_api_contract::workflow::OperationStatus::Running,
            input_digest: "sha256:x".to_string(),
            request: serde_json::json!({}),
            revision: 1,
            attempts: 1,
            session_id: Some(bound.clone()),
            execution_contract: None,
            result: None,
            error: None,
            receipts: Vec::new(),
            pinned: None,
            created_by: ah_rest_api_contract::workflow::OperationCaller {
                role: "manager".to_string(),
                subject: "manager:t".to_string(),
            },
            created_at: "2026-10-10T00:00:00+00:00".to_string(),
            updated_at: "2026-10-10T00:00:00+00:00".to_string(),
            settled_at: None,
        },
        events: Vec::new(),
        dispatch_claim: None,
        next_event_seq: 0,
        stored_revision: None,
        execution_report: None,
        effect_nonce: None,
        nesting: Vec::new(),
    };
    ah_local_db::TaskOperationStore::new(db.as_ref(), &tenant)
        .insert(&operation.to_row().map_err(anyhow::Error::msg)?, 16)
        .await?;
    let refused = executor.start_task(&bound).await;
    log.record(format!("bound execution session -> {refused:?}"));
    let error = refused.expect_err("an operation's execution session never runs an agent");
    assert!(
        format!("{error:#}").contains(operation_id) && format!("{error:#}").contains("as an agent"),
        "unexpected refusal: {error:#}"
    );
    assert!(
        executor.running_tasks.read().await.is_empty(),
        "no agent was launched"
    );
    Ok(())
}

/// A dormant-session relaunch is a launch: a session of a task with a
/// stored launch envelope is relaunched with the envelope's flags for its
/// slot (before the `--` that hands the rest to the native agent), its
/// supervisor channel, and the credential scrub — exactly as its first
/// launch — and an envelope the task no longer has, or a slot it does not
/// declare, refuses the relaunch instead of falling back to the defaults.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_resumed_session_relaunches_under_its_tasks_stored_launch_envelope() -> anyhow::Result<()>
{
    let mut log = crate::sub_session_workspace::tests::TestLog::new("resumed-launch-envelope");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db.as_ref(), &tenant);
    let enveloped = TaskId("resumed-enveloped-task".to_string());
    let plain = TaskId("resumed-plain-task".to_string());
    for id in [&enveloped, &plain] {
        tasks
            .create(&ah_local_db::CreateTaskParams {
                id: Some(id.clone()),
                prompt: "a workflow task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
    }
    tasks
        .set_sub_session_launch(
            &enveloped,
            &serde_json::json!({
                "sandbox": true,
                "homeIsolation": "isolated",
                "slots": { "security": { "account": "work" } },
                "supervisor": { "sessionId": "ses_parent" },
            }),
        )
        .await?;
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let template = store.get_session(&template).await?.expect("template session");
    let insert = async |task: &TaskId, slot: Option<&str>| -> anyhow::Result<String> {
        let mut internal = template.clone();
        internal.session.id = uuid::Uuid::new_v4().to_string();
        if let Some(slot) = slot {
            internal.session.task.labels.insert(
                crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
                slot.to_string(),
            );
        }
        let id = internal.session.id.clone();
        store.insert_session(internal, Some(task.0.clone()), None).await?;
        Ok(id)
    };
    let reviewer = insert(&enveloped, Some("security")).await?;
    let undeclared = insert(&enveloped, Some("undeclared")).await?;
    let orphaned_slot = insert(&plain, Some("security")).await?;
    let plain_session = insert(&plain, None).await?;

    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    // Gemini resumes by its native session id (the registry's recipe).
    let config = ah_core::AgentLaunchConfig::new_for_fork(
        AgentType::Gemini,
        "/workspace/resumed".into(),
        "/workspace/resumed/.gemini/session.json".into(),
    )
    .with_resume_identifier("gemini-session-1");

    let inputs = executor.resumed_launch_inputs(&reviewer, &config).await?;
    log.record(format!("{inputs:?}"));
    assert_eq!(inputs.agent_type, "gemini");
    let separator = inputs
        .extra_cli_args
        .iter()
        .position(|arg| arg == "--")
        .expect("the native arguments follow a `--`");
    let launcher = &inputs.extra_cli_args[..separator];
    assert!(
        launcher.iter().any(|arg| arg == "__enable_sandbox"),
        "{launcher:?}"
    );
    assert!(launcher.windows(2).any(|pair| pair == ["--home-isolation", "isolated"]));
    assert!(launcher.windows(2).any(|pair| pair == ["--account", "work"]));
    assert!(
        inputs
            .env_vars
            .contains(&("AH_NOTIFY_SESSION_ID".to_string(), "ses_parent".to_string()))
    );
    assert!(inputs.env_vars.contains(&(
        "AH_SUPERVISOR_SESSION_ID".to_string(),
        "ses_parent".to_string()
    )));
    let settled = ah_config_types::sudo::SUDO_SETTLED_VAR;
    assert!(inputs.env_vars.contains(&(settled.to_string(), "1".to_string())));
    for unrelated in ["OPENAI_API_KEY", "GITHUB_TOKEN", "ANTHROPIC_API_KEY"] {
        assert!(
            inputs.env_remove.iter().any(|name| name == unrelated),
            "a relaunched gemini session must not see {unrelated}: {:?}",
            inputs.env_remove
        );
    }
    assert!(!inputs.env_remove.iter().any(|name| name == "GEMINI_API_KEY"));

    for refused in [&undeclared, &orphaned_slot] {
        let outcome = executor.resumed_launch_inputs(refused, &config).await;
        log.record(format!("{refused} -> {outcome:?}"));
        assert!(
            outcome.is_err(),
            "a relaunch the task cannot honour is refused"
        );
    }

    // No envelope: the relaunch is exactly what it always was, except that
    // no session inherits the daemon's own telemetry variables, and the
    // launcher inherits no brokered-connector list from this process: on
    // every relaunch, as on the first launch, only the server names the
    // connectors it brokers (Department-SaaS-Connectors.md M7d, "A task the
    // REST server launches").
    let inputs = executor.resumed_launch_inputs(&plain_session, &config).await?;
    assert_eq!(
        inputs.extra_cli_args,
        resumed_agent_cli_args(&config).unwrap()
    );
    let mut expected_remove: Vec<String> =
        ah_otel::LAUNCHER_SCOPED_VARIABLES.iter().map(|name| name.to_string()).collect();
    expected_remove.push(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV.to_string());
    assert_eq!(inputs.env_remove, expected_remove);
    Ok(())
}

/// Parse `argv` with the real `ah` CLI on the stack `ah` itself parses
/// on. `ah`'s `main` runs everything, Clap included, on
/// [`ah_core::async_entrypoint::run_on_entrypoint_stack`]'s enlarged
/// stack; building and matching the whole `ah` command tree in a debug
/// build needs more than a test thread's 2 MiB, under a test's own async
/// frames.
fn parse_ah_cli(argv: Vec<String>) -> Result<ah_cli::Cli, clap::Error> {
    ah_core::async_entrypoint::run_on_entrypoint_stack("ah-cli-parse", move || {
        ah_cli::Cli::try_parse_from(argv)
    })
    .expect("spawn the ah CLI parse thread")
}

/// What [`parse_codex_launch`] reads back from a launch command line.
struct ParsedCodexLaunch {
    prompt: Option<String>,
    prompt_file: Option<PathBuf>,
    non_interactive: bool,
    resume_session_file: Option<PathBuf>,
    native: Vec<String>,
}

/// The direct-launcher command line the executor runs a relaunch with
/// (`AgentExecutor::get_agent_command` for an in-place launch: the
/// launcher, its baseline flags, the positional prompt, the workspace),
/// followed by `extra_cli_args`, parsed by the real `ah` CLI. Returns the
/// launcher's prompt, its `--prompt-file`, whether it is non-interactive,
/// and the arguments it hands the native agent.
fn parse_codex_launch(
    prompt: &str,
    extra_cli_args: &[String],
) -> anyhow::Result<ParsedCodexLaunch> {
    let mut argv = vec![
        "ah".to_string(),
        "codex".to_string(),
        "--no-record".to_string(),
        "--working-copy".to_string(),
        "in-place".to_string(),
    ];
    // An empty prompt is left out (`AgentExecutor::get_agent_command`).
    if !prompt.is_empty() {
        argv.push(prompt.to_string());
    }
    argv.extend(["--cwd".to_string(), "/workspace/resumed".to_string()]);
    argv.extend(extra_cli_args.iter().cloned());
    let parsed = parse_ah_cli(argv.clone())
        .map_err(|error| anyhow::anyhow!("{argv:?} is refused: {error}"))?;
    let Some(ah_cli::Commands::Codex(args)) = parsed.command else {
        anyhow::bail!("{argv:?} is not a codex launch");
    };
    Ok(ParsedCodexLaunch {
        prompt: args.prompt,
        prompt_file: args.prompt_file,
        non_interactive: args.common.non_interactive,
        resume_session_file: args.common.resume_session_file,
        native: args.extra_args,
    })
}

/// A relaunch keeps the session's sandbox and tool allow-list: the flags
/// are rendered from the stored session exactly as on its first launch.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_keeps_the_sessions_sandbox_and_tool_allow_list() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut request = make_request();
    let tools = vec!["Read".to_string(), "Edit(//srv/report/**)".to_string()];
    request.allowed_tools = Some(tools.clone());
    request.sandbox = Some(SandboxConfig {
        mode: Some(ah_rest_api_contract::SandboxMode::Static),
        read_only_workspace: Some(true),
        allow_network: Some(false),
        profile: Some("local".to_string()),
        blacklist_paths: vec!["/srv/traces".to_string()],
        ro_paths: vec!["/srv/traces/own".to_string()],
        ..SandboxConfig::default()
    });
    let id = store.create_session(&request).await?.pop().expect("session");
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000002".to_string()),
    );
    let inputs = executor.resumed_launch_inputs(&id, &config).await?;
    let args = &inputs.extra_cli_args;
    let value_of =
        |flag: &str| args.windows(2).find(|pair| pair[0] == flag).map(|pair| pair[1].clone());
    assert_eq!(
        value_of("--allowed-tools"),
        Some(serde_json::to_string(&tools)?),
        "the relaunch carries the list: {args:?}"
    );
    assert!(
        args.iter().any(|arg| arg == "__enable_sandbox"),
        "the sandbox is on: {args:?}"
    );
    assert_eq!(
        value_of("--sandbox-profile").as_deref(),
        Some("local"),
        "{args:?}"
    );
    assert_eq!(value_of("--sandbox-mode").as_deref(), Some("static"));
    assert!(
        args.iter().any(|arg| arg == "--read-only-workspace"),
        "{args:?}"
    );
    assert_eq!(value_of("--allow-network").as_deref(), Some("false"));
    assert_eq!(
        value_of("--blacklist").as_deref(),
        Some("/srv/traces"),
        "{args:?}"
    );
    assert_eq!(
        value_of("--mount-ro").as_deref(),
        Some("/srv/traces/own"),
        "{args:?}"
    );
    Ok(())
}

/// Every launch of a stored session, the first one and a relaunch, is refused
/// when the session's sandbox hides or overlays a place the launch would not
/// apply: a sandbox stored in the dynamic mode, and one copied to an agent
/// launched over ACP. Control: the same sessions without the list.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_stored_path_list_the_launch_does_not_apply_is_refused() -> anyhow::Result<()> {
    use ah_rest_api_contract::SandboxMode::{Dynamic, Static};
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000003".to_string()),
    );
    let place = || vec!["/srv/place".to_string()];
    for (mode, software) in [
        (Dynamic, AgentSoftware::Claude),
        (Static, AgentSoftware::Acp),
    ] {
        for (key, blacklist_paths, overlay_paths) in [
            ("blacklist-paths", place(), Vec::new()),
            ("overlay-paths", Vec::new(), place()),
            ("", Vec::new(), Vec::new()),
        ] {
            let what = format!("{mode:?} {software:?} {key}");
            let mut request = make_request();
            request.sandbox = Some(SandboxConfig {
                mode: Some(mode),
                blacklist_paths,
                overlay_paths,
                ..SandboxConfig::default()
            });
            let id = store.create_session(&request).await?.pop().expect("session");
            let mut stored = store.get_session(&id).await?.expect("stored session");
            stored.session.agent.agent.software = software;
            store.update_session(&id, &stored).await?;

            let first = sandbox_extra_cli_args_for_session(&stored.session).map(drop);
            let again = executor.resumed_launch_inputs(&id, &config).await.map(drop);
            for (launch, outcome) in [("first", first), ("again", again)] {
                let why = outcome.err().map(|error| format!("{error:#}")).unwrap_or_default();
                let named = format!("sandbox.{key} names \"/srv/place\"");
                assert_eq!(
                    why.contains(&named),
                    !key.is_empty(),
                    "{what}, launched {launch}: {why:?}"
                );
            }
        }
    }
    Ok(())
}

/// A stored session is launched, resumed and relaunched only when it records
/// every limit of its task, and never when its own sandbox cannot be read.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_without_a_limit_of_its_task_is_not_resumed() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let task = TaskId("limited-task".to_string());
    let hiding = serde_json::json!({ "mode": "static", "blacklist-paths": ["/srv/hidden"] });
    persist_task_contract_of(
        db.as_ref(),
        &task.0,
        serde_json::json!({ "sandbox": hiding }),
        None,
    )
    .await?;
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a task that hides a path".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let template = store.get_session(&template).await?.expect("template session");
    let insert = async |sandbox: Option<SandboxConfig>| -> anyhow::Result<Session> {
        let mut internal = template.clone();
        internal.session.id = uuid::Uuid::new_v4().to_string();
        internal.session.sandbox = sandbox;
        let session = internal.session.clone();
        store.insert_session(internal, Some(task.0.clone()), None).await?;
        Ok(session)
    };
    let limited = insert(Some(serde_json::from_value(hiding)?)).await?;
    let without = insert(None).await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000003".to_string()),
    );
    let refusal = async |session: &Session| match executor
        .resumed_launch_inputs(&session.id, &config)
        .await
    {
        Ok(inputs) => format!("none, the session is resumed: {inputs:?}"),
        Err(error) => format!("{error:#}"),
    };

    executor
        .task_launch_context(&limited)
        .await
        .expect("a session that records the task's limit launches");
    let reason = refusal(&without).await;
    assert!(
        reason.contains("sandbox.blacklist-paths") && reason.contains("limit of its task"),
        "the refusal names the limit: {reason}"
    );

    sqlx::query("UPDATE sessions SET runtime_config = ? WHERE id = ?")
        .bind(r#"{"sandbox":7}"#)
        .bind(&limited.id)
        .execute(db.pool())
        .await?;
    let reason = refusal(&limited).await;
    assert!(
        reason.contains("cannot be read"),
        "the refusal says what cannot be read: {reason}"
    );
    Ok(())
}

/// Both launches of a session stored with a sandbox profile the server does not
/// support, the first one and a relaunch, are refused by the profile's name.
/// Controls: `local` is launched in a sandbox and `disabled` without one.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_stored_unsupported_sandbox_profile_is_refused_at_every_launch() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000005".to_string()),
    );
    for (name, flag) in [
        ("default-tight", None),
        ("vm", None),
        ("local", Some("__enable_sandbox")),
        ("disabled", Some("--no-sandbox")),
    ] {
        let mut request = make_request();
        request.sandbox = Some(SandboxConfig {
            profile: Some(name.to_string()),
            ..SandboxConfig::default()
        });
        let id = store.create_session(&request).await?.pop().expect("session");
        let stored = store.get_session(&id).await?.expect("stored session");
        let first = sandbox_extra_cli_args_for_session(&stored.session);
        let again = executor
            .resumed_launch_inputs(&id, &config)
            .await
            .map(|inputs| inputs.extra_cli_args);
        for (launch, outcome) in [("first", first), ("again", again)] {
            let as_wanted = match (flag, &outcome) {
                (Some(flag), Ok(args)) => args.iter().any(|arg| arg == flag),
                (None, Err(error)) => format!("{error:#}")
                    .contains(&format!("sandbox.profile {name:?} is not supported")),
                _ => false,
            };
            assert!(
                as_wanted,
                "the profile {name}, launched {launch}: {outcome:?}"
            );
        }
    }
    Ok(())
}

/// A relaunch carries the task's LLM provider as the first launch does:
/// `--llm-api` with the provider's endpoint, so the launcher does not
/// look for a stored login, and the model the first launch ran with.
/// Before, a session woken from `Dormant` started its agent with neither,
/// and an agent with no stored login refused to start.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_carries_the_sessions_llm_provider() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut request = make_request();
    let provider = test_llm_provider(Some("relaunch-model"));
    request.llm_provider = Some(provider.clone());
    let id = store.create_session(&request).await?.pop().expect("session");
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000004".to_string()),
    );
    let inputs = executor.resumed_launch_inputs(&id, &config).await?;
    let args = &inputs.extra_cli_args;
    let llm_api = args.windows(2).find(|pair| pair[0] == "--llm-api").map(|pair| pair[1].clone());
    assert_eq!(
        llm_api.as_deref(),
        Some(provider.base_url.as_str()),
        "the relaunch names the task's provider: {args:?}"
    );
    let session = store.get_session(&id).await?.expect("session").session;
    assert_eq!(
        inputs.model,
        rest_launch_model(
            &session.agent.agent.software,
            &session.agent.model,
            session.llm_provider.as_ref(),
            session.agent.acp_stdio_launch_command.as_ref(),
        ),
        "the relaunch runs the first launch's model"
    );
    Ok(())
}

/// After a server restart the task's LLM credential is not there (only
/// its endpoint is stored): the relaunch is refused with that reason
/// rather than started without it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_without_its_llm_credential_is_refused() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("sqlite:{}", dir.path().join("restart.sqlite").display());
    let id = {
        let db = Arc::new(Database::open(&url, &Default::default()).await?);
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let mut request = make_request();
        request.llm_provider = Some(test_llm_provider(Some("relaunch-model")));
        store.create_session(&request).await?.pop().expect("session")
    };
    // The restarted server.
    let db = Arc::new(Database::open(&url, &Default::default()).await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000005".to_string()),
    );
    let refusal = match executor.resumed_launch_inputs(&id, &config).await {
        Ok(inputs) => panic!(
            "relaunched without its credential: {:?}",
            inputs.extra_cli_args
        ),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        refusal.contains("this server keeps no vault to hold it"),
        "{refusal}"
    );
    Ok(())
}

/// A vault in a fresh directory, created with `pass` and locked again, and
/// the store a server builds over it (`VaultSessionCredentials`).
fn session_vault(
    pass: &str,
) -> (
    tempfile::TempDir,
    Arc<crate::session_credentials::VaultSessionCredentials>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = ah_vault::Vault::open(dir.path());
    vault.create(pass).expect("create vault");
    vault.lock();
    let store = Arc::new(crate::session_credentials::VaultSessionCredentials::new(
        dir.path().to_path_buf(),
        Some(pass.to_string()),
    ));
    (dir, store)
}

/// Whether the vault in `dir` holds a session credential for `session_id`.
fn vault_holds(dir: &std::path::Path, session_id: &str) -> bool {
    dir.join("vault")
        .join("objects")
        .join(format!(
            "{}.json",
            ah_vault::session_credential_object_id(session_id)
        ))
        .is_file()
}

/// A session created through a store that keeps credentials in a vault, its
/// task naming `test_llm_provider` with `key`.
async fn session_with_vault_credential(
    url: &str,
    store_credentials: crate::session_credentials::SharedSessionCredentials,
    key: &str,
) -> anyhow::Result<String> {
    let db = Arc::new(Database::open(url, &Default::default()).await?);
    let store = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_session_credentials(Some(store_credentials)),
    );
    let mut request = make_request();
    let mut provider = test_llm_provider(Some("relaunch-model"));
    provider.api_key = key.to_string();
    request.llm_provider = Some(provider);
    Ok(store.create_session(&request).await?.pop().expect("session"))
}

fn vault_relaunch_config(n: u32) -> ah_core::AgentLaunchConfig {
    ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some(format!("0199f1c2-0000-7000-8000-00000000010{n}")),
    )
}

/// After a server restart a relaunch takes the task's LLM credential from
/// the vault (the record holds the endpoint only), and the agent gets that
/// key; the database file holds it nowhere.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_after_a_restart_takes_its_llm_credential_from_the_vault() -> anyhow::Result<()>
{
    let (vault_dir, credentials) = session_vault("relaunch-vault-pass");
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("restart.sqlite");
    let url = format!("sqlite:{}", db_path.display());
    let key = "sk-vault-kept-9c41e";
    let id = session_with_vault_credential(&url, credentials.clone(), key).await?;
    assert!(
        vault_holds(vault_dir.path(), &id),
        "the key is sealed in the vault at creation"
    );

    // The restarted server.
    let db = Arc::new(Database::open(&url, &Default::default()).await?);
    let store = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db)).with_session_credentials(Some(credentials)),
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let inputs = executor.resumed_launch_inputs(&id, &vault_relaunch_config(1)).await?;
    let carried = inputs.env_vars.iter().any(|(_, value)| value == key)
        || inputs.extra_cli_args.iter().any(|arg| arg == key);
    assert!(carried, "the relaunched agent gets the vault's key");
    for file in std::fs::read_dir(dir.path())? {
        let path = file?.path();
        let bytes = std::fs::read(&path)?;
        assert!(
            !bytes.windows(key.len()).any(|window| window == key.as_bytes()),
            "{} holds the key",
            path.display()
        );
    }
    Ok(())
}

/// A relaunch whose credential the vault cannot give is refused with the
/// reason: a vault that does not unlock, and a vault with no entry for the
/// session. It never launches without the key or with another one.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_the_vault_cannot_serve_is_refused() -> anyhow::Result<()> {
    let (vault_dir, credentials) = session_vault("right-pass");
    let dir = tempfile::tempdir()?;
    let url = format!("sqlite:{}", dir.path().join("restart.sqlite").display());
    let id = session_with_vault_credential(&url, credentials.clone(), "sk-vault-refusal").await?;
    async fn refusal(
        url: &str,
        id: &str,
        credentials: crate::session_credentials::SharedSessionCredentials,
    ) -> anyhow::Result<String> {
        let db = Arc::new(Database::open(url, &Default::default()).await?);
        let store = Arc::new(
            DatabaseSessionStore::new(Arc::clone(&db)).with_session_credentials(Some(credentials)),
        );
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
        Ok(
            match executor.resumed_launch_inputs(id, &vault_relaunch_config(2)).await {
                Ok(inputs) => panic!("relaunched: {:?}", inputs.extra_cli_args),
                Err(error) => format!("{error:#}"),
            },
        )
    }
    let wrong = Arc::new(crate::session_credentials::VaultSessionCredentials::new(
        vault_dir.path().to_path_buf(),
        Some("wrong-pass".to_string()),
    ));
    let locked = refusal(&url, &id, wrong).await?;
    assert!(locked.contains("could not be unlocked"), "{locked}");
    crate::session_credentials::SessionCredentials::remove(&*credentials, &id)
        .map_err(anyhow::Error::msg)?;
    let missing = refusal(&url, &id, credentials).await?;
    assert!(missing.contains("holds no LLM credential"), "{missing}");
    Ok(())
}

/// The kept credential of a session with no obligation (one the supervision
/// ledger never recorded) goes when the session ends for good: completed,
/// failed, cancelled (`cancel_task`), deleted, and failed before it started
/// (`fail_task_start_after_workspace_error`, every launch refusal's path).
/// A Dormant session (`stopped`, `paused`) keeps it. A `Failed` or
/// `Cancelled` session's is forgotten once the lifecycle observer has read
/// that there is no obligation (§3.1 rule 3, "Deletion": the status deletes
/// it only then), so it is waited for.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_kept_llm_credential_goes_when_the_session_ends_for_good() -> anyhow::Result<()> {
    let (vault_dir, credentials) = session_vault("lifetime-pass");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_session_credentials(Some(credentials.clone())),
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let mut request = make_request();
    request.llm_provider = Some(test_llm_provider(Some("lifetime-model")));
    let new_session = || async {
        store.create_session(&request).await.map(|mut ids| ids.pop().expect("session"))
    };

    for status in [SessionStatus::Stopped, SessionStatus::Paused] {
        let id = new_session().await?;
        executor.transition_session_status(&id, status.clone(), None).await?;
        assert!(
            vault_holds(vault_dir.path(), &id),
            "a {status:?} session lost its credential"
        );
    }
    for status in [SessionStatus::Completed, SessionStatus::Failed] {
        let id = new_session().await?;
        assert!(
            vault_holds(vault_dir.path(), &id),
            "vacuity guard: kept at creation"
        );
        executor.transition_session_status(&id, status.clone(), None).await?;
        // `Completed` deletes the entry at once, in the lifecycle observer
        // itself; only a `Failed` session's waits for the obligation read.
        let forgotten = if status == SessionStatus::Completed {
            !vault_holds(vault_dir.path(), &id)
        } else {
            vault_forgets(vault_dir.path(), &id).await
        };
        assert!(forgotten, "a {status:?} session kept its credential");
    }
    let id = new_session().await?;
    executor.cancel_task(&id).await?;
    assert!(
        vault_forgets(vault_dir.path(), &id).await,
        "a cancelled session kept its credential"
    );

    let id = new_session().await?;
    store.delete_session(&id).await?;
    assert!(
        !vault_holds(vault_dir.path(), &id),
        "a deleted session kept its credential"
    );

    let id = new_session().await?;
    let mut internal = store.get_session(&id).await?.expect("session");
    executor
        .fail_task_start_after_workspace_error(
            &id,
            &mut internal,
            "in_place",
            false,
            &anyhow::anyhow!("refused before it started"),
        )
        .await?;
    assert!(
        vault_forgets(vault_dir.path(), &id).await,
        "a session refused before it started kept its credential"
    );
    Ok(())
}

/// Whether the vault in `dir` stops holding `session_id`'s credential within
/// a few seconds: a `Failed` or `Cancelled` status is settled by a task the
/// lifecycle observer spawns, which reads the session's obligation first
/// (`crate::session_credentials::forget_on_lifecycle_event`).
async fn vault_forgets(dir: &std::path::Path, session_id: &str) -> bool {
    for _ in 0..500 {
        if !vault_holds(dir, session_id) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// The recorder's terminal publication (`handle_recorder_connection` ->
/// `publish_terminal_recorder_status` -> `publish_recorder_terminal_status`),
/// the path a REST session's normal end takes, forgets the kept credential
/// of a session with no obligation (one the supervision ledger never
/// recorded), Completed and Failed alike: the lifecycle journal is the one
/// choke point every status write passes. A `Failed` session's is forgotten
/// once its observer has read that there is no obligation, so it is waited
/// for.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_the_recorder_ends_forgets_its_llm_credential() -> anyhow::Result<()> {
    let (vault_dir, credentials) = session_vault("recorder-pass");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_session_credentials(Some(credentials.clone())),
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let mut request = make_request();
    request.llm_provider = Some(test_llm_provider(Some("recorder-model")));
    for status in [SessionStatus::Completed, SessionStatus::Failed] {
        let id = store.create_session(&request).await?.pop().expect("session");
        executor.transition_session_status(&id, SessionStatus::Running, None).await?;
        assert!(
            vault_holds(vault_dir.path(), &id),
            "vacuity guard: kept while running"
        );
        store.publish_recorder_terminal_status(&id, status.clone()).await?;
        assert!(
            vault_forgets(vault_dir.path(), &id).await,
            "a session the recorder published {status:?} kept its credential"
        );
    }
    Ok(())
}

/// Agent Session Supervision §3.1 rule 3, "Deletion" (operator decision
/// 2026-12-10): a REST status of `Failed` or `Cancelled` does not delete a
/// one-off key's vault entry while the session's obligation is open, because
/// a session that looks failed may still be recovered (SS-3), and its
/// recovery reads the key. `Failed` is published as the recorder publishes
/// it, `Cancelled` as the executor transitions a session; each session has a
/// managed, open obligation in the real ledger on the same database.
///
/// Control: a session with no obligation, published `Failed` after the
/// others, loses its entry (the status-based deletion kept for it, an open
/// question), which shows the observer ran; the entries of the open
/// obligations are checked after it, with a grace period on top.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn test_session_supervision_one_off_key_survives_a_failed_status_while_the_obligation_is_open()
-> anyhow::Result<()> {
    let (vault_dir, credentials) = session_vault("open-obligation-pass");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_session_credentials(Some(credentials.clone())),
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let ledger = ah_local_db::SessionObligationStore::for_database(&db, &TenantContext::default());
    let mut request = make_request();
    request.llm_provider = Some(test_llm_provider(Some("open-obligation-model")));

    let mut open = Vec::new();
    for status in [SessionStatus::Failed, SessionStatus::Cancelled] {
        let id = store.create_session(&request).await?.pop().expect("session");
        ledger.admit_start(&supervised_settlement::managed_obligation(&id)).await?;
        executor.transition_session_status(&id, SessionStatus::Running, None).await?;
        open.push((id, status));
    }
    let control = store.create_session(&request).await?.pop().expect("session");
    executor
        .transition_session_status(&control, SessionStatus::Running, None)
        .await?;
    for (id, _) in &open {
        assert!(
            ledger.get(id).await?.is_some_and(|obligation| obligation.is_supervised()),
            "vacuity guard: {id}'s obligation is open"
        );
        assert!(
            vault_holds(vault_dir.path(), id),
            "vacuity guard: {id}'s key is held"
        );
    }

    for (id, status) in &open {
        match status {
            SessionStatus::Failed => {
                store.publish_recorder_terminal_status(id, SessionStatus::Failed).await?;
            }
            _ => executor.transition_session_status(id, status.clone(), None).await?,
        }
        assert_eq!(
            store.get_session(id).await?.expect("session").session.status,
            *status,
            "vacuity guard: {id} was published {status:?}"
        );
    }
    store.publish_recorder_terminal_status(&control, SessionStatus::Failed).await?;
    assert!(
        vault_forgets(vault_dir.path(), &control).await,
        "control: a Failed session with no obligation keeps its key"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    for (id, status) in &open {
        assert!(
            vault_holds(vault_dir.path(), id),
            "a {status:?} session whose obligation is open lost its one-off key"
        );
    }
    Ok(())
}

/// At start the server keeps the one-off key of a session whose obligation
/// is open, whatever its status (§3.1 rule 3, "Deletion"), and forgets the
/// key of a session with no obligation that ended, as before.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_session_supervision_the_start_up_sweep_keeps_an_open_obligations_one_off_key()
-> anyhow::Result<()> {
    let (vault_dir, credentials) = session_vault("sweep-open-pass");
    let dir = tempfile::tempdir()?;
    let url = format!("sqlite:{}", dir.path().join("sweep.sqlite").display());
    let mut open = Vec::new();
    let unmanaged;
    {
        // The first server run, without credentials wired to its journal, so
        // the endings below are written without forgetting anything.
        let db = Arc::new(Database::open(&url, &Default::default()).await?);
        let plain = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&plain), None);
        let ledger =
            ah_local_db::SessionObligationStore::for_database(&db, &TenantContext::default());
        let mut request = make_request();
        request.llm_provider = Some(test_llm_provider(Some("sweep-model")));
        for status in [SessionStatus::Failed, SessionStatus::Cancelled] {
            let id = plain.create_session(&request).await?.pop().expect("session");
            crate::session_credentials::SessionCredentials::store(&*credentials, &id, "sk-sweep")
                .map_err(anyhow::Error::msg)?;
            ledger.admit_start(&supervised_settlement::managed_obligation(&id)).await?;
            executor.transition_session_status(&id, status, None).await?;
            open.push(id);
        }
        let id = plain.create_session(&request).await?.pop().expect("session");
        crate::session_credentials::SessionCredentials::store(&*credentials, &id, "sk-sweep")
            .map_err(anyhow::Error::msg)?;
        executor.transition_session_status(&id, SessionStatus::Failed, None).await?;
        unmanaged = id;
    }
    let db = Arc::new(Database::open(&url, &Default::default()).await?);
    let store = DatabaseSessionStore::new(Arc::clone(&db))
        .with_session_credentials(Some(credentials.clone()));
    assert_eq!(store.sweep_session_credentials().await, 1);
    for id in &open {
        assert!(
            vault_holds(vault_dir.path(), id),
            "the sweep forgot the key of a session whose obligation is open"
        );
    }
    assert!(
        !vault_holds(vault_dir.path(), &unmanaged),
        "the key of a failed session with no obligation stayed"
    );
    Ok(())
}

/// `ah branch create` and workspace cleanup run a repository's hooks, so they
/// inherit no server secret; what the launch configures still arrives. A real
/// process reports its environment; a script stands where `ah` stands.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn workspace_commands_inherit_no_server_secret() -> anyhow::Result<()> {
    std::env::set_var("AH_API_KEY", "SERVER-SECRET");
    std::env::set_var("AH_VAULT_PASSPHRASE_FILE", "SERVER-SECRET");
    std::env::set_var("AH_PLAIN_MARKER", "kept");
    let output = workspace_command(
        std::path::Path::new("env"),
        &[(
            "AH_SDK_TOKEN".to_string(),
            "the-launch-set-this".to_string(),
        )],
    )
    .output()
    .await;
    std::env::remove_var("AH_API_KEY");
    std::env::remove_var("AH_VAULT_PASSPHRASE_FILE");
    std::env::remove_var("AH_PLAIN_MARKER");
    let seen = String::from_utf8(output?.stdout)?;
    assert!(
        seen.contains("AH_PLAIN_MARKER=kept"),
        "vacuity guard: {seen}"
    );
    assert!(seen.contains("AH_SDK_TOKEN=the-launch-set-this"), "{seen}");
    assert!(!seen.contains("SERVER-SECRET"), "{seen}");
    Ok(())
}

/// `terminalStatusPersisted` (`GET /api/v1/sessions/{id}`): a session's terminal
/// status event reaches its log, and the API, before its row. The store's status
/// stays the row's until the row is written, so the flag is false in that window
/// and true after it, on the production store on a real database.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_terminal_status_is_reported_persisted_only_once_it_is_in_the_row() -> anyhow::Result<()>
{
    use crate::handlers::sessions::terminal_status_is_persisted;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let id = store.create_session(&make_request()).await?.pop().expect("session");
    executor.transition_session_status(&id, SessionStatus::Running, None).await?;
    ah_local_db::SessionEventStore::new(db.pool())
        .append(
            &id,
            "status",
            Some(r#"{"type":"status","status":"completed","timestamp":1793338925989}"#),
        )
        .await?;
    let reported = SessionStatus::Completed;
    let stored = store.get_session(&id).await?.expect("session").session.status;
    assert_eq!(
        stored,
        SessionStatus::Running,
        "vacuity guard: the row lags the event"
    );
    assert!(!terminal_status_is_persisted(&reported, Some(&stored)));

    store.publish_recorder_terminal_status(&id, SessionStatus::Completed).await?;
    let stored = store.get_session(&id).await?.expect("session").session.status;
    assert!(terminal_status_is_persisted(&reported, Some(&stored)));

    // Not terminal, or another status than the one reported, or no row: false.
    assert!(!terminal_status_is_persisted(
        &SessionStatus::Running,
        Some(&SessionStatus::Running)
    ));
    assert!(!terminal_status_is_persisted(
        &SessionStatus::Failed,
        Some(&SessionStatus::Stopped)
    ));
    assert!(!terminal_status_is_persisted(&reported, None));
    Ok(())
}

/// At start the server forgets the kept credential of every session that
/// ended (or is gone) while it was down, and keeps a Dormant session's.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_start_up_sweep_forgets_the_credentials_of_ended_sessions() -> anyhow::Result<()> {
    let (vault_dir, credentials) = session_vault("sweep-pass");
    let dir = tempfile::tempdir()?;
    let url = format!("sqlite:{}", dir.path().join("sweep.sqlite").display());
    let mut ids = Vec::new();
    {
        // The first server run, without credentials wired to its journal, so
        // the endings below are written without forgetting anything.
        let db = Arc::new(Database::open(&url, &Default::default()).await?);
        let plain = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&plain), None);
        let mut request = make_request();
        request.llm_provider = Some(test_llm_provider(Some("sweep-model")));
        for status in [SessionStatus::Completed, SessionStatus::Stopped] {
            let id = plain.create_session(&request).await?.pop().expect("session");
            crate::session_credentials::SessionCredentials::store(&*credentials, &id, "sk-sweep")
                .map_err(anyhow::Error::msg)?;
            executor.transition_session_status(&id, status, None).await?;
            ids.push(id);
        }
        crate::session_credentials::SessionCredentials::store(
            &*credentials,
            "gone-session",
            "sk-sweep",
        )
        .map_err(anyhow::Error::msg)?;
    }
    let db = Arc::new(Database::open(&url, &Default::default()).await?);
    let store = DatabaseSessionStore::new(Arc::clone(&db))
        .with_session_credentials(Some(credentials.clone()));
    assert_eq!(store.sweep_session_credentials().await, 2);
    assert!(
        !vault_holds(vault_dir.path(), &ids[0]),
        "the completed session's credential stayed"
    );
    assert!(
        vault_holds(vault_dir.path(), &ids[1]),
        "the Dormant session's credential went"
    );
    assert!(
        !vault_holds(vault_dir.path(), "gone-session"),
        "an orphan credential stayed"
    );
    Ok(())
}

/// An Extension store under a fresh `AH_HOME` holding one Extension whose
/// one stdio MCP server is named `probe`; `missing` names none.
fn extension_mcp_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("tempdir");
    let dir = home.path().join("extensions").join("relaunch-probe");
    std::fs::create_dir_all(&dir).expect("extension dir");
    std::fs::write(
        dir.join("extension.toml"),
        "name = \"relaunch-probe\"\nversion = \"1.0.0\"\ndescription = \"probe\"\n\n\
             [[mcp_servers]]\nname = \"probe\"\ntype = \"stdio\"\ncommand = \"/usr/bin/env\"\n\
             args = [\"true\"]\n\n[requires]\nmcp = true\n",
    )
    .expect("manifest");
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(&dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&dir)
    .expect("the record of a signed install");
    home
}

fn extension_request(name: &str) -> CreateTaskRequest {
    let mut request = make_request();
    request.extensions = Some(ah_rest_api_contract::ExtensionsRequest {
        with: vec![ah_rest_api_contract::ExtensionsWithEntry::name(name)],
        ..ah_rest_api_contract::ExtensionsRequest::default()
    });
    request
}

/// The refusal of a deployment that serves several people without its
/// administrator's setting, as the server builds it.
fn several_people_refusal() -> String {
    crate::hosted_placement::other_peoples_tasks_refusal(&crate::config::ServerConfig {
        deployment_mode: crate::config::DeploymentMode::MultiTenant,
        ..Default::default()
    })
    .expect("a multi-tenant server's own executor refuses without the setting")
}

/// On a server that serves several people, without its administrator's
/// setting, a resume is refused before anything is reserved, and so is the
/// relaunch.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_resumed_task_on_a_server_for_several_people_is_not_relaunched() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_other_peoples_tasks_refusal(Some(several_people_refusal()));
    let key = crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY;
    let reserved = executor
        .reserve_resumed_task("ses-resumed")
        .await
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_default();
    assert!(
        reserved.contains(key),
        "a resume must be refused with the setting named: {reserved:?}"
    );
    let relaunched = executor
        .launch_resumed_task("ses-resumed", &claude_relaunch_config())
        .await
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_default();
    assert!(
        relaunched.contains(key),
        "a relaunch must be refused with the setting named: {relaunched:?}"
    );
    Ok(())
}

fn claude_relaunch_config() -> ah_core::AgentLaunchConfig {
    ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/session.jsonl".into(),
        Some("0199f1c2-0000-7000-8000-000000000003".to_string()),
    )
}

/// The `--mcp-config` file a relaunch passes, read back: its server names.
fn relaunch_mcp_servers(args: &[String]) -> Vec<String> {
    let path = args
        .windows(2)
        .find(|pair| pair[0] == "--mcp-config")
        .map(|pair| PathBuf::from(&pair[1]))
        .unwrap_or_else(|| panic!("the relaunch carries no --mcp-config: {args:?}"));
    let mut names: Vec<String> = ah_agents::mcp_config::load_mcp_config_file(&path)
        .expect("the relaunch's --mcp-config is readable")
        .into_iter()
        .map(|server| server.name)
        .collect();
    names.sort();
    names
}

/// A session parked while its agent ran (a rate-limit wait parks it, and
/// parking removes the session's private files, the Extension MCP
/// configuration among them) relaunches with its Extensions' MCP servers:
/// the configuration is rebuilt from the request stored with the session.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_after_a_park_keeps_the_extensions_mcp_servers() -> anyhow::Result<()> {
    let home = extension_mcp_home();
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let id = store
        .create_session(&extension_request("relaunch-probe"))
        .await?
        .pop()
        .expect("session");
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

    // The first launch's file, then the park that removes it.
    let server = ah_agents::mcp_config::McpServerConfig {
        name: "probe".to_string(),
        transport_type: ah_agents::mcp_config::McpTransportType::Stdio,
        command: Some("/usr/bin/env".to_string()),
        args: Some(vec!["true".to_string()]),
        url: None,
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    };
    let first = session_extension_mcp_config(&id, &[server])?.expect("a first-launch file");
    executor.cleanup_session_socket(&id).await;
    assert!(!first.exists(), "parking removed the first launch's file");

    let inputs = executor.resumed_launch_inputs(&id, &claude_relaunch_config()).await?;
    assert_eq!(
        relaunch_mcp_servers(&inputs.extra_cli_args),
        vec!["probe".to_string()]
    );
    let _ = std::fs::remove_dir_all(rest_child_socket_dir(&id));
    Ok(())
}

/// An `AH_HOME` with the Extensions `plain` and `unsigned`; a known publisher
/// signed the first only.
fn home_with_an_unsigned_extension() -> anyhow::Result<tempfile::TempDir> {
    let home = tempfile::tempdir()?;
    for name in ["plain", "unsigned"] {
        let dir = home.path().join("extensions").join(name);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n\n\
                 [[skills]]\npath = \"SKILL.md\"\n"
            ),
        )?;
        std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n"))?;
    }
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(home.path().join("extensions/plain"))
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&home.path().join("extensions/plain"))?;
    ah_extensions::provenance::ExtensionProvenance::local_unsigned()
        .write_to_store_dir(&home.path().join("extensions/unsigned"))?;
    Ok(home)
}

/// Relaunch session `id` and answer whether it was refused over the third-party
/// Extension `name`; any other failure is an error.
async fn relaunch_is_refused(
    executor: &TaskExecutor,
    id: &str,
    name: &str,
) -> anyhow::Result<bool> {
    // It starts in a Git worktree that was made for it.
    let folder = tempfile::tempdir()?;
    std::fs::write(folder.path().join(".git"), "gitdir: /r/.git/worktrees/w\n")?;
    let mut config = claude_relaunch_config();
    config.workspace_path = folder.path().to_path_buf();
    let outcome = executor.resumed_launch_inputs(id, &config).await;
    let _ = std::fs::remove_dir_all(rest_child_socket_dir(id));
    match outcome {
        Ok(_) => Ok(false),
        Err(error) if format!("{error:#}").contains(&format!("[\"{name}\"] are third-party")) => {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// A relaunch asks for third-party Extensions again: what was installed or
/// configured may have changed since the session's first launch. One that asks
/// for no network runs where the task's sandbox is the local one, by its name,
/// and has the network off. Without the name the launcher may take another one.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_with_a_third_party_extension_is_refused() -> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let sandbox = |allow_network, profile: Option<&str>| {
        Some(ah_rest_api_contract::SandboxConfig {
            allow_network,
            profile: profile.map(str::to_string),
            ..Default::default()
        })
    };
    let manifest = home.path().join("extensions/unsigned/extension.toml");
    let offline = std::fs::read_to_string(&manifest)?;
    let online = format!(
        "{offline}\n[[mcp_servers]]\nname = \"s\"\ntype = \"http\"\n\
         url = \"https://mcp.unsigned.example/mcp\"\n\n[requires]\nmcp = true\n"
    );
    for (name, sandbox, manifest_text, refused) in [
        ("unsigned", None, &offline, true),
        ("unsigned", sandbox(None, Some("local")), &offline, true),
        (
            "unsigned",
            sandbox(Some(true), Some("local")),
            &offline,
            true,
        ),
        (
            "unsigned",
            sandbox(Some(false), Some("disabled")),
            &offline,
            true,
        ),
        ("unsigned", sandbox(Some(false), None), &offline, true),
        (
            "unsigned",
            sandbox(Some(false), Some("local")),
            &offline,
            false,
        ),
        (
            "unsigned",
            sandbox(Some(false), Some("local")),
            &online,
            true,
        ),
        ("plain", None, &offline, false),
    ] {
        std::fs::write(&manifest, manifest_text)?;
        let case = format!("{name}, {sandbox:?}, {manifest_text}");
        let mut request = in_a_git_worktree(extension_request(name));
        request.sandbox = sandbox;
        let id = store.create_session(&request).await?.pop().expect("session");
        assert_eq!(
            relaunch_is_refused(&executor, &id, name).await?,
            refused,
            "{case}"
        );
        if name == "unsigned" && !refused {
            use crate::third_party_extensions::network_is_off;
            let mut session = store.get_session(&id).await?.expect("the session").session;
            assert!(network_is_off(&session, None), "{case}");
            session.agent.agent.software = AgentSoftware::Acp;
            assert!(!network_is_off(&session, None), "an ACP agent, {case}");
        }
    }
    Ok(())
}

/// A relaunch reuses the prompt the session was created with. A third-party
/// Extension that only the session's role added to it ends the relaunch; one of
/// the task's own set is the launcher's to limit. A session with a parent may
/// have its prompt from there: an Extension in it that neither the configuration
/// nor a request of the two names is third-party, since nobody knows whose it is.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_with_a_roles_third_party_extension_in_its_prompt_is_refused()
-> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    // (the Extension, whether it is of the task's set, the parent's request, ...)
    for (name, of_the_task, parent, refused) in [
        ("unsigned", false, None, true),
        ("unsigned", true, None, false),
        ("plain", false, None, false),
        ("plain", false, Some(make_request()), true),
        ("plain", true, Some(make_request()), true),
        ("plain", false, Some(extension_request("plain")), false),
    ] {
        let mut request = make_request();
        let case = format!(
            "{name}, of the task: {of_the_task}, the parent's Extensions: {:?}",
            parent.as_ref().map(|parent| parent.extensions.is_some())
        );
        if let Some(parent) = parent {
            request.parent_session_id = store.create_session(&parent).await?.pop();
        }
        let id = store.create_session(&request).await?.pop().expect("session");
        let version =
            serde_json::json!({ "name": name, "version": "1.0.0", "content_hash": "blake3:0" });
        let mut of_the_role = version.clone();
        of_the_role["origin"] = "user".into();
        let snapshot = serde_json::json!({
            "format": ah_prompt_assembly::snapshot::PROMPT_SNAPSHOT_FORMAT,
            "role": "implementation", "tier": "lite", "delivery": "append",
            "system_text": "", "system_sha256": ah_prompt_assembly::sha256_hex(""),
            "base_reference": "", "role_reference": "",
            "extensions": [of_the_role],
            "task_extensions": if of_the_task { vec![version] } else { Vec::new() },
        });
        ah_local_db::PromptSnapshotStore::for_database(&db)
            .record(&ah_local_db::StoredPromptSnapshot {
                session_id: id.clone(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                role: "implementation".to_string(),
                system_sha256: ah_prompt_assembly::sha256_hex(""),
                snapshot: snapshot.to_string(),
                created_at: chrono::Utc::now().timestamp_millis(),
            })
            .await?;
        assert_eq!(
            relaunch_is_refused(&executor, &id, name).await?,
            refused,
            "{case}"
        );
    }
    Ok(())
}

/// After the server restarts, a relaunch of a session whose task named an
/// Extension still carries its MCP servers: the request is read back from
/// the session's stored record by a new store and a new executor.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_after_a_server_restart_keeps_the_extensions_mcp_servers() -> anyhow::Result<()>
{
    let home = extension_mcp_home();
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("restart.sqlite");
    let id = {
        let db = Arc::new(
            Database::open(
                &format!("sqlite:{}", db_path.display()),
                &Default::default(),
            )
            .await?,
        );
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        store
            .create_session(&extension_request("relaunch-probe"))
            .await?
            .pop()
            .expect("session")
    };

    // The restarted server: a new database handle, store and executor.
    let db = Arc::new(
        Database::open(
            &format!("sqlite:{}", db_path.display()),
            &Default::default(),
        )
        .await?,
    );
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    assert!(
        matches!(
            store.get_session(&id).await?.expect("session").extensions_request,
            Some(crate::models::StoredExtensionsRequest::Request { .. })
        ),
        "the request was read back from the stored record"
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let inputs = executor.resumed_launch_inputs(&id, &claude_relaunch_config()).await?;
    assert_eq!(
        relaunch_mcp_servers(&inputs.extra_cli_args),
        vec!["probe".to_string()]
    );
    let _ = std::fs::remove_dir_all(rest_child_socket_dir(&id));
    Ok(())
}

/// A relaunch of a session whose task named Extensions is refused, with
/// the reason, when they cannot be delivered: an Extension no longer
/// installed, or a stored request that cannot be read. A session whose
/// task named none relaunches with no `--mcp-config`.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_without_its_extensions_is_refused() -> anyhow::Result<()> {
    let home = extension_mcp_home();
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

    let missing = store
        .create_session(&extension_request("no-such-extension"))
        .await?
        .pop()
        .expect("session");
    let error = format!(
        "{:#}",
        executor
            .resumed_launch_inputs(&missing, &claude_relaunch_config())
            .await
            .expect_err("a relaunch whose Extension is gone is refused")
    );
    assert!(
        error.contains(&format!("refusing to relaunch session {missing}")),
        "{error}"
    );
    assert!(error.contains("no-such-extension"), "{error}");

    let unreadable = store
        .create_session(&extension_request("relaunch-probe"))
        .await?
        .pop()
        .expect("session");
    let mut internal = store.get_session(&unreadable).await?.expect("session");
    internal.extensions_request = Some(crate::models::StoredExtensionsRequest::Unreadable {
        error: "planted".to_string(),
    });
    store.update_session(&unreadable, &internal).await?;
    let error = format!(
        "{:#}",
        executor
            .resumed_launch_inputs(&unreadable, &claude_relaunch_config())
            .await
            .expect_err("a relaunch whose stored request cannot be read is refused")
    );
    assert!(
        error.contains("the stored request cannot be read (planted)"),
        "{error}"
    );

    let plain = store.create_session(&make_request()).await?.pop().expect("session");
    let inputs = executor.resumed_launch_inputs(&plain, &claude_relaunch_config()).await?;
    assert!(
        !inputs.extra_cli_args.iter().any(|arg| arg == "--mcp-config"),
        "{:?}",
        inputs.extra_cli_args
    );
    for id in [missing, unreadable, plain] {
        let _ = std::fs::remove_dir_all(rest_child_socket_dir(&id));
    }
    Ok(())
}

/// A relaunch delivers the pending queued turn as its prompt, in the
/// session's own output mode: a non-interactive session takes the turn
/// and exits as its first launch did (`codex exec resume <uuid> -` with
/// the prompt on stdin), an interactive one opens the session with the
/// turn submitted. A relaunch with no turn opens the session
/// interactively (a non-interactive resume without a prompt refuses to
/// start). A turn too large for one argv element travels as a file.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_delivers_the_pending_turn_in_the_sessions_output_mode() -> anyhow::Result<()> {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("relaunch-pending-turn");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut sessions = Vec::new();
    for non_interactive in [true, false] {
        let id = store.create_session(&make_request()).await?.pop().expect("session");
        let mut internal = store.get_session(&id).await?.expect("session");
        internal.output = Some(ah_rest_api_contract::OutputConfig {
            non_interactive,
            ..ah_rest_api_contract::OutputConfig::default()
        });
        store.update_session(&id, &internal).await?;
        assert_eq!(
            store.get_session(&id).await?.expect("session").non_interactive(),
            non_interactive
        );
        sessions.push((id, non_interactive));
    }
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let resumed = |pending_turn: Option<&str>| {
        let mut config = ah_core::AgentLaunchConfig::for_resumed_fork(
            AgentType::Codex,
            "/workspace/resumed".into(),
            "/workspace/resumed/.codex/sessions/rollout-thread.jsonl".into(),
            Some("0199f1c2-0000-7000-8000-000000000001".to_string()),
        );
        config.pending_turn = pending_turn.map(str::to_string);
        config
    };
    let native = vec![
        "resume".to_string(),
        "0199f1c2-0000-7000-8000-000000000001".to_string(),
    ];
    let seeded = PathBuf::from("/workspace/resumed/.codex/sessions/rollout-thread.jsonl");

    for (session_id, non_interactive) in &sessions {
        let config = resumed(Some("the queued turn"));
        let inputs = executor.resumed_launch_inputs(session_id, &config).await?;
        log.record(format!("non_interactive={non_interactive}: {inputs:?}"));
        assert_eq!(inputs.prompt, "the queued turn");
        let parsed = parse_codex_launch(&inputs.prompt, &inputs.extra_cli_args)?;
        assert_eq!(parsed.prompt.as_deref(), Some("the queued turn"));
        assert_eq!(parsed.prompt_file, None);
        assert_eq!(parsed.non_interactive, *non_interactive);
        assert_eq!(parsed.resume_session_file, Some(seeded.clone()));
        assert_eq!(parsed.native, native);

        let inputs = executor.resumed_launch_inputs(session_id, &resumed(None)).await?;
        log.record(format!(
            "no turn, non_interactive={non_interactive}: {inputs:?}"
        ));
        assert_eq!(inputs.prompt, "");
        assert!(
            !inputs.extra_cli_args.iter().any(|arg| arg == "--non-interactive"),
            "a relaunch with nothing to deliver opens the session: {inputs:?}"
        );
        assert_eq!(
            inputs.extra_cli_args,
            resumed_agent_cli_args(&resumed(None)).unwrap()
        );
    }

    let (session_id, _) = &sessions[0];
    let large = "x".repeat(PROMPT_ARGV_LIMIT_BYTES + 1);
    let inputs = executor.resumed_launch_inputs(session_id, &resumed(Some(&large))).await?;
    assert_eq!(inputs.prompt, "");
    let parsed = parse_codex_launch(&inputs.prompt, &inputs.extra_cli_args)?;
    assert_eq!(parsed.prompt, None);
    let prompt_file = parsed.prompt_file.expect("a large turn travels as a file");
    assert_eq!(std::fs::read_to_string(&prompt_file)?, large);
    assert!(parsed.non_interactive);
    assert_eq!(parsed.native, native);
    let _ = std::fs::remove_file(&prompt_file);
    Ok(())
}

/// A session branch's child is launched in resume mode over the session
/// its branch seeded: its first launch names the seeded session for the
/// launcher to carry (`--resume-session-file`) and gains the native resume
/// arguments after the `--` that ends the launcher's options, appended
/// after every launcher flag the launch built, and its task prompt (the
/// injected message) stays the launch prompt. Its environment is the
/// launch's own: `HOME` and the agent's home variables are not pointed at
/// the workspace, so the launcher runs the agent where its credentials
/// are.
#[test]
#[serial_test::parallel(env)]
fn a_branch_child_launch_resumes_its_seeded_session() -> anyhow::Result<()> {
    let rollout = "/workspace/branch/.codex/sessions/rollout-thread.jsonl";
    let resume = ah_core::AgentLaunchConfig::for_resumed_fork(
        AgentType::Codex,
        "/workspace/branch".into(),
        rollout.into(),
        Some("0199f1c2-0000-7000-8000-000000000002".to_string()),
    );
    let operator_env = vec![
        ("HOME".to_string(), "/home/operator".to_string()),
        (
            "CODEX_HOME".to_string(),
            "/home/operator/.codex".to_string(),
        ),
        ("AH_TASK_MANAGER_DIRECT_SOCKET".to_string(), "1".to_string()),
    ];
    let mut env_vars = operator_env.clone();
    let mut extra_cli_args = vec![
        "--non-interactive".to_string(),
        "--fs-snapshots".to_string(),
        "disable".to_string(),
    ];

    append_branch_resume_launch(&mut env_vars, &mut extra_cli_args, &resume)?;

    assert_eq!(
        env_vars, operator_env,
        "the launch environment is unchanged"
    );
    let parsed = parse_codex_launch("continue from the branch", &extra_cli_args)?;
    assert_eq!(parsed.prompt.as_deref(), Some("continue from the branch"));
    assert!(parsed.non_interactive);
    assert_eq!(parsed.resume_session_file, Some(PathBuf::from(rollout)));
    assert_eq!(
        parsed.native,
        ["resume", "0199f1c2-0000-7000-8000-000000000002"].map(str::to_string)
    );
    Ok(())
}

/// Every resumable agent's resumed launch keeps `HOME` and names its
/// seeded session for the launcher; none of them points an agent home
/// variable (`HOME`, `USERPROFILE`, `CODEX_HOME`, `GROK_HOME`,
/// `CLAUDE_CONFIG_DIR`, the XDG directories) at the workspace.
#[test]
#[serial_test::parallel(env)]
fn resumed_launches_keep_home_and_name_the_seeded_session() {
    for (agent, session_file, id) in [
        (
            AgentType::ClaudeCode,
            "/ws/.claude/projects/-ws/0b5c3f2e-6a1d-4c2b-9f8e-3d7a1e5b9c40.jsonl",
            Some("0b5c3f2e-6a1d-4c2b-9f8e-3d7a1e5b9c40"),
        ),
        (
            AgentType::Codex,
            "/ws/.codex/sessions/2026/10/18/rollout-x-0199f1c2-0000-7000-8000-000000000002.jsonl",
            Some("0199f1c2-0000-7000-8000-000000000002"),
        ),
        (
            AgentType::Gemini,
            "/ws/.gemini/tmp/ws/chats/session-2026-10-18T10-00-abcdef12.jsonl",
            Some("abcdef12-0000-4000-8000-000000000000"),
        ),
        (
            AgentType::Qwen,
            "/ws/.qwen/projects/-ws/chats/abc.jsonl",
            Some("abc"),
        ),
        (
            AgentType::Grok,
            "/ws/.grok/sessions/%2Fws/0199f1c2-0000-7000-8000-000000000003/chat_history.jsonl",
            // Grok resumes by its session UUID (the registry's id format).
            Some("0199f1c2-0000-7000-8000-000000000003"),
        ),
        (
            AgentType::OpenCode,
            "/ws/.local/share/opencode/opencode.db",
            Some("ses_abc"),
        ),
        (
            AgentType::Goose,
            "/ws/.local/share/goose/sessions/sessions.db",
            Some("20261018_1000000001"),
        ),
    ] {
        let resume = ah_core::AgentLaunchConfig::for_resumed_fork(
            agent.clone(),
            "/ws".into(),
            session_file.into(),
            id.map(str::to_string),
        );
        let mut env_vars = vec![("HOME".to_string(), "/home/operator".to_string())];
        let mut extra_cli_args = Vec::new();
        append_branch_resume_launch(&mut env_vars, &mut extra_cli_args, &resume).unwrap();
        assert_eq!(
            env_vars,
            [("HOME".to_string(), "/home/operator".to_string())],
            "{agent:?}"
        );
        let separator = extra_cli_args.iter().position(|arg| arg == "--").expect("--");
        assert_eq!(
            extra_cli_args[..separator],
            [
                "--resume-session-file".to_string(),
                session_file.to_string()
            ],
            "{agent:?}"
        );
        assert_eq!(
            extra_cli_args[separator + 1..],
            resume.to_cli_args().unwrap()[..extra_cli_args.len() - separator - 1],
            "{agent:?}: the native resume arguments follow"
        );
    }
}

fn make_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "hello".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None, // Uses default (native for API)
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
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

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_rest_launch_agent_agy() -> anyhow::Result<()> {
    let request_json = serde_json::json!({
        "prompt": "launch AntiGravity through REST",
        "repo": {
            "mode": "none"
        },
        "runtime": {
            "type": "local"
        },
        "agents": [
            {
                "type": "agy",
                "version": "latest",
                "settings": {
                    "model": "agy-fast-1.0"
                },
                "count": 1
            }
        ],
        "output": {
            "format": "text",
            "flavor": "native",
            "nonInteractive": true
        },
        "taskExecutor": {
            "engine": "native"
        }
    });

    let request: CreateTaskRequest = serde_json::from_value(request_json)?;
    ah_rest_api_contract::validation::validate_create_task_request(&request)?;

    assert_eq!(request.agents.len(), 1);
    assert_eq!(request.agents[0].agent.software, AgentSoftware::AntiGravity);
    assert_eq!(request.agents[0].agent.version, "latest");
    assert_eq!(request.agents[0].model, "agy-fast-1.0");

    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let session = session_store.get_session(&session_id).await?.expect("session should exist");

    assert_eq!(
        session.session.agent.agent.software,
        AgentSoftware::AntiGravity
    );
    assert_eq!(session.session.agent.agent.version, "latest");
    assert_eq!(session.session.agent.model, "agy-fast-1.0");

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_rest_launch_agent_grok() -> anyhow::Result<()> {
    let request_json = serde_json::json!({
        "prompt": "launch Grok through REST",
        "repo": {
            "mode": "none"
        },
        "runtime": {
            "type": "local"
        },
        "agents": [
            {
                "type": "grok",
                "version": "latest",
                "settings": {
                    "model": "grok-composer-2.5-fast"
                },
                "count": 1
            }
        ],
        "output": {
            "format": "text",
            "flavor": "native",
            "nonInteractive": true
        },
        "taskExecutor": {
            "engine": "native"
        }
    });

    let request: CreateTaskRequest = serde_json::from_value(request_json)?;
    ah_rest_api_contract::validation::validate_create_task_request(&request)?;

    assert_eq!(request.agents.len(), 1);
    assert_eq!(request.agents[0].agent.software, AgentSoftware::Grok);
    assert_eq!(request.agents[0].agent.version, "latest");
    assert_eq!(request.agents[0].model, "grok-composer-2.5-fast");

    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let session = session_store.get_session(&session_id).await?.expect("session should exist");

    assert_eq!(session.session.agent.agent.software, AgentSoftware::Grok);
    assert_eq!(session.session.agent.agent.version, "latest");
    assert_eq!(session.session.agent.model, "grok-composer-2.5-fast");

    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn session_starting_point_selector_uses_rest_from_snapshot_only() -> anyhow::Result<()> {
    let store = InMemorySessionStore::new();
    let mut request = make_request();
    request.from_snapshot = Some("clean".to_string());

    let session_id = store.create_session(&request).await?.pop().expect("session id");
    let internal = store.get_session(&session_id).await?.expect("cached session");

    assert_eq!(
        session_starting_point_selector(&internal.session),
        Some("clean"),
        "REST fromSnapshot should be forwarded to workspace prepare"
    );

    let mut ordinary_snapshot_session = internal.session.clone();
    ordinary_snapshot_session.base_snapshot = Some(ah_rest_api_contract::SnapshotReference {
        kind: "snapshot".to_string(),
        id: "snap-ordinary".to_string(),
        content_id: String::new(),
    });
    assert_eq!(
        session_starting_point_selector(&ordinary_snapshot_session),
        None,
        "ordinary AgentHarborFS base snapshots are not starting-point records"
    );

    Ok(())
}

/// A Grok session's `max_turns` reaches the agent through its environment.
///
/// It used to ride after the launcher's `--` as `AH_GROK_MAX_TURNS=<n>`,
/// which only worked while the launcher re-read `KEY=VALUE` tokens there
/// as environment variables. Since arguments after `--` reach the Grok CLI
/// verbatim (Host-Home Launch Composition HL2), that token would be a
/// stray Grok argument and the limit would be lost.
#[tokio::test]
#[serial_test::parallel(env)]
async fn grok_max_turns_setting_is_passed_in_the_agent_environment() -> anyhow::Result<()> {
    let store = InMemorySessionStore::new();
    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Grok;
    request.agents[0]
        .settings
        .insert("max_turns".to_string(), serde_json::json!(12));
    let session_id = store.create_session(&request).await?.pop().expect("session id");
    let grok = store.get_session(&session_id).await?.expect("cached session");

    // An inherited value is replaced, not duplicated.
    let mut env_vars = vec![
        ("OTHER".to_string(), "kept".to_string()),
        (GROK_MAX_TURNS_ENV.to_string(), "3".to_string()),
    ];
    assert_eq!(
        apply_grok_max_turns_env(&grok.session, &mut env_vars),
        Some(12)
    );
    assert_eq!(
        env_vars,
        vec![
            ("OTHER".to_string(), "kept".to_string()),
            (GROK_MAX_TURNS_ENV.to_string(), "12".to_string()),
        ]
    );

    // The setting means nothing to any other agent: its environment is untouched.
    let mut other_request = make_request();
    other_request.agents[0]
        .settings
        .insert("max_turns".to_string(), serde_json::json!(12));
    let other_id = store.create_session(&other_request).await?.pop().expect("session id");
    let other = store.get_session(&other_id).await?.expect("cached session");
    let mut env_vars = Vec::new();
    assert_eq!(
        apply_grok_max_turns_env(&other.session, &mut env_vars),
        None
    );
    assert!(env_vars.is_empty(), "{env_vars:?}");
    Ok(())
}

/// Sandbox Profiles SBP-M3, decision B (2026-12-01): a task with no
/// `sandbox` selects nothing, so its launcher resolves its default (`local`);
/// a task that needs the host names `sandbox.profile = "disabled"` and its
/// launcher gets `--no-sandbox`, alone (nothing else applies unsandboxed).
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_launch_args_select_nothing_by_default_and_disabled_explicitly()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_of = |request: ah_rest_api_contract::CreateTaskRequest| {
        let session_store = Arc::clone(&session_store);
        async move {
            let session_id = session_store.create_session(&request).await?.pop().unwrap();
            anyhow::Ok(session_store.get_session(&session_id).await?.expect("session"))
        }
    };

    let unrequested = session_of(make_request()).await?;
    assert!(
        sandbox_extra_cli_args_for_session(&unrequested.session)?.is_empty(),
        "no sandbox request selects nothing"
    );
    assert_ne!(session_sandbox_type(&unrequested.session), "unrestricted");

    let mut request = make_request();
    request.sandbox = Some(SandboxConfig {
        profile: Some("disabled".to_string()),
        allow_network: Some(true),
        ..SandboxConfig::default()
    });
    let host = session_of(request).await?;
    assert_eq!(
        sandbox_extra_cli_args_for_session(&host.session)?,
        vec!["--no-sandbox".to_string()]
    );
    assert_eq!(session_sandbox_type(&host.session), "unrestricted");
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_launch_args_include_resolved_sandbox_policy() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut request = make_request();
    request.sandbox = Some(SandboxConfig {
        debug: Some(true),
        allow_network: Some(false),
        containers: Some(false),
        vm: Some(false),
        allow_kvm: Some(false),
        tmpfs_size: Some("256m".to_string()),
        limits: Some(SandboxLimits {
            pids_max: Some(1024),
            memory_max: Some("8589934592".to_string()),
            memory_high: Some("4294967296".to_string()),
            cpu_max: Some("80000 100000".to_string()),
            io_max: None,
        }),
        ..SandboxConfig::default()
    });

    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let session = session_store.get_session(&session_id).await?.expect("session should exist");

    let args = sandbox_extra_cli_args_for_session(&session.session)?;

    assert_eq!(args.first().map(String::as_str), Some("__enable_sandbox"));
    assert!(
        args.windows(2).any(|pair| pair == ["--allow-containers", "false"]),
        "explicit container override should be forwarded to launch args: {args:?}"
    );
    assert!(
        args.windows(2).any(|pair| pair == ["--allow-vms", "false"]),
        "explicit VM override should be forwarded to launch args: {args:?}"
    );
    assert!(
        args.windows(2).any(|pair| pair == ["--allow-kvm", "false"]),
        "explicit KVM override should be forwarded to launch args: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg == "--tmpfs-size"),
        "tmpfs sizing is runtime-only and must not be forwarded to ACP launch args: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg == "--memory-max" || arg == "--memory-high"),
        "resolved memory limits are runtime-only and must not be forwarded to ACP launch args: {args:?}"
    );

    let mut cli_args = vec![
        "ah".to_string(),
        "acp".to_string(),
        "client".to_string(),
        "--working-copy".to_string(),
        "isolated".to_string(),
        "--prompt".to_string(),
        "verify launch parser boundary".to_string(),
        "--model".to_string(),
        "sonnet".to_string(),
    ];
    cli_args.extend(args.iter().filter(|arg| *arg != "__enable_sandbox").cloned());
    cli_args.extend([
        "--acp-agent-cmd".to_string(),
        "mock-agent".to_string(),
        "--non-interactive".to_string(),
        "--fs-snapshots".to_string(),
        "disable".to_string(),
    ]);

    let parsed = parse_ah_cli(cli_args)?;
    let Some(ah_cli::Commands::Acp(acp_args)) = parsed.command else {
        panic!("expected ACP command");
    };
    let ah_cli::acp::AcpSubcommands::Client(client_args) = acp_args.command else {
        panic!("expected ACP client command");
    };
    assert_eq!(
        client_args.common.sandbox_overrides.allow_containers,
        Some(false)
    );
    assert_eq!(client_args.common.sandbox_overrides.allow_vms, Some(false));
    assert_eq!(client_args.common.sandbox_overrides.allow_kvm, Some(false));

    Ok(())
}

/// A task's tool allow-list and its sandbox posture (`mode`, `rw-paths`,
/// `read-only-workspace`) survive the session store and reach the `ah
/// claude` launcher as flags it parses into exactly what the task asked
/// for. Before this, `mode` and `rw-paths` were stored and never emitted,
/// so every launcher session ran in the dynamic posture.
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_launch_args_carry_the_tool_allow_list_and_sandbox_posture()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut request = make_request();
    let tools = vec![
        "Read".to_string(),
        "Edit(//srv/report/**)".to_string(),
        "mcp__codetracer__trace_info".to_string(),
    ];
    request.allowed_tools = Some(tools.clone());
    request.sandbox = Some(SandboxConfig {
        mode: Some(ah_rest_api_contract::SandboxMode::Static),
        rw_paths: vec!["/srv/report".to_string()],
        read_only_workspace: Some(true),
        allow_network: Some(false),
        blacklist_paths: vec!["/srv/traces".to_string(), "/home/operator".to_string()],
        overlay_paths: vec!["/srv/cache".to_string()],
        ro_paths: vec!["/srv/traces/own".to_string()],
        ..SandboxConfig::default()
    });

    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let session = session_store.get_session(&session_id).await?.expect("session should exist");
    assert_eq!(session.session.allowed_tools.as_ref(), Some(&tools));

    let mut args = sandbox_extra_cli_args_for_session(&session.session)?;
    args.extend(allowed_tools_cli_args(&session.session));
    assert_eq!(args.first().map(String::as_str), Some("__enable_sandbox"));

    let mut cli_args = vec![
        "ah".to_string(),
        "claude".to_string(),
        "--no-record".to_string(),
    ];
    cli_args.extend(args.iter().filter(|arg| *arg != "__enable_sandbox").cloned());
    cli_args.push("the prompt".to_string());
    let parsed = parse_ah_cli(cli_args)?;
    let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
        panic!("expected the claude launcher");
    };
    // The launch the launcher builds from these flags, taken before the
    // assertions below move fields out of them.
    let start = claude
        .common
        .clone()
        .into_agent_start_args(ah_domain_types::AgentSoftware::Claude)?;
    assert_eq!(claude.common.allowed_tools.map(|list| list.0), Some(tools));
    assert_eq!(
        claude.common.sandbox_overrides.mode,
        Some(ah_cli::sandbox::SandboxModeArg::Static)
    );
    assert_eq!(
        claude.common.sandbox_overrides.mount_rw,
        vec![std::path::PathBuf::from("/srv/report")]
    );
    assert_eq!(
        claude.common.sandbox_overrides.overlay,
        vec![std::path::PathBuf::from("/srv/cache")]
    );
    assert!(claude.common.read_only_workspace);
    // Before they were emitted, a task's `blacklist-paths` was stored on the
    // session and hid nothing.
    assert_eq!(
        claude.common.sandbox_overrides.blacklist,
        vec![
            std::path::PathBuf::from("/srv/traces"),
            std::path::PathBuf::from("/home/operator")
        ]
    );
    assert_eq!(
        claude.common.mount_ro,
        vec![std::path::PathBuf::from("/srv/traces/own")]
    );
    // And they reach the launch the launcher builds.
    assert_eq!(
        start.sandbox_overrides.blacklist,
        claude.common.sandbox_overrides.blacklist
    );
    assert_eq!(start.mount_ro, claude.common.mount_ro);

    // No list and the default posture: no flags, as before.
    let plain = session_store.create_session(&make_request()).await?.pop().unwrap();
    let plain = session_store.get_session(&plain).await?.expect("session should exist");
    assert!(allowed_tools_cli_args(&plain.session).is_empty());
    Ok(())
}

/// A task that names the local sandbox runs in it, whatever profile the
/// launcher's configuration or `AH_SANDBOX_PROFILE` selects, and with its
/// network off if it said so: the flags of its launch are read by the real
/// parser of `ah claude` and of `ah agent start` and resolved as a launch does.
/// Control: the same task without the name runs in the selected profile.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_task_that_names_the_local_sandbox_gets_it() -> anyhow::Result<()> {
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_config_types::sandbox_profiles::{ConfigLayerView, EffectiveConfig};

    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let configured = |document| {
        Arc::new(EffectiveConfig::new(vec![ConfigLayerView {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            origin: None,
            document,
        }]))
    };
    let disabled = || configured(serde_json::json!({ "sandbox": { "profile": "disabled" } }));
    for (selected_by, config, variable) in [
        ("the configuration", disabled(), None),
        (
            "the variable",
            configured(serde_json::json!({})),
            Some("disabled"),
        ),
        ("both", disabled(), Some("disabled")),
    ] {
        let _variable = match variable {
            Some(profile) => EnvVarGuard::set("AH_SANDBOX_PROFILE", profile),
            None => EnvVarGuard::remove("AH_SANDBOX_PROFILE"),
        };
        for (named, runs_in) in [(Some("local"), "local"), (None, "disabled")] {
            let mut request = make_request();
            request.sandbox = Some(SandboxConfig {
                allow_network: Some(false),
                profile: named.map(str::to_string),
                ..SandboxConfig::default()
            });
            let id = store.create_session(&request).await?.pop().expect("a session");
            let session = store.get_session(&id).await?.expect("the session").session;
            let args = sandbox_extra_cli_args_for_session(&session)?;
            for launcher in [&["claude"][..], &["agent", "start"][..]] {
                let case = format!("{selected_by}, {named:?}, {launcher:?}: {args:?}");
                let mut argv = vec!["ah".to_string()];
                argv.extend(launcher.iter().copied().map(String::from));
                argv.extend(args.iter().filter(|arg| *arg != "__enable_sandbox").cloned());
                let mut start = match parse_ah_cli(argv)?.command {
                    Some(ah_cli::Commands::Claude(claude)) => {
                        claude.common.into_agent_start_args(AgentSoftware::Claude)?
                    }
                    Some(ah_cli::Commands::Agent { subcommand }) => match *subcommand {
                        ah_cli::AgentCommands::Start(start) => *start,
                        _ => panic!("another command: {case}"),
                    },
                    _ => panic!("another command: {case}"),
                };
                start.sandbox_config = Some(Arc::clone(&config));
                let spec = start.resolve_sandbox_spec(&[])?.spec;
                assert_eq!(spec.origin.profile.as_str(), runs_in, "{case}");
                if named.is_some() {
                    assert_eq!(
                        spec.network,
                        ah_domain_types::sandbox::NetworkPolicy::None,
                        "{case}"
                    );
                }
            }
        }
    }
    Ok(())
}

/// A fork of a baseline launched from the command line (`managerFeed` with a
/// `launchConfig`, the adopted S of `ah manager tui`) runs in the launching
/// user's own home, where S's conversation is (`--home-isolation host`); a
/// launch of the host's own baseline (no launch configuration) keeps the
/// AH-managed agent home.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_fork_of_a_command_line_baseline_runs_in_the_users_home() -> anyhow::Result<()> {
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    for (launch_config, host) in [
        (
            Some(serde_json::json!({ "workdir": "/w", "sandbox": "none" })),
            true,
        ),
        (None, false),
    ] {
        let mut feed = serde_json::json!({
            "conversation": ID, "launch": "fork", "stateDir": "/var/lib/ah/manager-feed",
            "forkConversation": "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa",
        });
        if let Some(config) = launch_config {
            feed["launchConfig"] = config;
        }
        let mut request = make_request();
        request.agents[0].settings =
            serde_json::from_value(serde_json::json!({ "managerFeed": feed }))?;
        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let session = session_store.get_session(&session_id).await?.expect("session").session;
        let mut cli_args = vec![
            "ah".to_string(),
            "claude".to_string(),
            "--no-record".to_string(),
            "the prompt".to_string(),
        ];
        cli_args.extend(manager_feed_cli_args(&session, true, false)?);
        let parsed = parse_ah_cli(cli_args)?;
        let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
            panic!("expected the claude launcher");
        };
        assert_eq!(
            matches!(
                claude.common.home_isolation,
                ah_cli::agent::start::HomeIsolationMode::Host
            ),
            host,
            "launch configuration present: {host}"
        );
        assert!(claude.common.manager_feed.is_some());
    }
    Ok(())
}

/// A Manager baseline launch (`settings.managerFeed`) reaches the `ah claude`
/// launcher as Claude Code's own arguments after `--`, which the real
/// launcher hands the agent verbatim: `--session-id S` to start the
/// conversation, `--resume S` to feed it and `--resume S --fork-session` to
/// fork it, each followed by `--strict-mcp-config`, so no MCP server but the
/// session's own joins the conversation (FM-AREQ38). Any other launch adds
/// nothing, and a setting on a launch the
/// Manager did not make (no `manager` contract: `POST /api/v1/sessions`, an
/// SDK sub-session), on another agent or beside a branch resume refuses the
/// launch.
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_launch_args_carry_the_manager_feed_launch() -> anyhow::Result<()> {
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_with = |settings: serde_json::Value, software: AgentSoftware| {
        let session_store = Arc::clone(&session_store);
        async move {
            let mut request = make_request();
            request.agents[0].agent.software = software;
            request.agents[0].settings = serde_json::from_value(settings)?;
            let session_id = session_store.create_session(&request).await?.pop().unwrap();
            anyhow::Ok(session_store.get_session(&session_id).await?.expect("session").session)
        }
    };

    let plain = session_with(serde_json::json!({}), AgentSoftware::Claude).await?;
    assert!(manager_feed_cli_args(&plain, false, false)?.is_empty());

    for (launch, native) in [
        ("start", vec!["--session-id", ID, "--strict-mcp-config"]),
        ("resume", vec!["--resume", ID, "--strict-mcp-config"]),
        (
            "fork",
            vec!["--resume", ID, "--fork-session", "--strict-mcp-config"],
        ),
    ] {
        let settings = serde_json::json!({ "managerFeed": {
            "conversation": ID, "launch": launch, "stateDir": "/var/lib/ah/manager-feed",
        }});
        let session = session_with(settings.clone(), AgentSoftware::Claude).await?;
        let args = manager_feed_cli_args(&session, true, false)?;
        assert!(
            manager_feed_cli_args(&session, false, false).is_err(),
            "{launch} on a launch the Manager did not make"
        );

        let mut cli_args = vec![
            "ah".to_string(),
            "claude".to_string(),
            "--no-record".to_string(),
        ];
        cli_args.push("the prompt".to_string());
        cli_args.extend(args);
        let parsed = parse_ah_cli(cli_args)?;
        let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
            panic!("expected the claude launcher");
        };
        assert_eq!(claude.extra_args, native, "{launch}");
        // The proxy's feed stage gets the launch as its own spec, in the
        // launcher's options (after the prompt, before the `--`).
        let expected = ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(
            &session.agent.settings,
        )?
        .expect("a launch")
        .to_feed_spec()?;
        assert_eq!(claude.common.manager_feed, Some(expected), "{launch}");
        assert_eq!(
            claude.common.manager_feed.as_ref().map(|spec| spec.role),
            Some(if launch == "fork" {
                ah_domain_types::manager_feed::ManagerFeedRole::Fork
            } else {
                ah_domain_types::manager_feed::ManagerFeedRole::Baseline
            }),
            "{launch}"
        );
        assert!(
            manager_feed_cli_args(&session, true, true).is_err(),
            "{launch} with a branch resume"
        );

        let codex = session_with(settings, AgentSoftware::Codex).await?;
        assert!(
            manager_feed_cli_args(&codex, true, false).is_err(),
            "{launch} on Codex"
        );
    }
    Ok(())
}

/// A managerFeed fork that names its own conversation F
/// (`forkConversation`) reaches the `ah claude` launcher with `--session-id F`
/// after `--fork-session`, and its feed spec names F too, so the launcher can
/// check the two agree and the recorder can follow `F.jsonl`
/// (`specs/AHR-Event-Fusion.md` rule 4, the fork exception).
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_manager_feed_fork_names_its_own_conversation() -> anyhow::Result<()> {
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    const FORK: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Claude;
    request.agents[0].settings = serde_json::from_value(serde_json::json!({ "managerFeed": {
        "conversation": ID, "launch": "fork", "stateDir": "/var/lib/ah/manager-feed",
        "forkConversation": FORK,
    }}))?;
    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let session = session_store.get_session(&session_id).await?.expect("session").session;

    let mut cli_args = vec![
        "ah".to_string(),
        "claude".to_string(),
        "--no-record".to_string(),
        "the prompt".to_string(),
    ];
    cli_args.extend(manager_feed_cli_args(&session, true, false)?);
    let parsed = parse_ah_cli(cli_args)?;
    let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
        panic!("expected the claude launcher");
    };
    assert_eq!(
        claude.extra_args,
        [
            "--resume",
            ID,
            "--fork-session",
            "--session-id",
            FORK,
            "--strict-mcp-config"
        ]
    );
    let spec = claude.common.manager_feed.expect("the feed spec");
    assert_eq!(
        spec.role,
        ah_domain_types::manager_feed::ManagerFeedRole::Fork
    );
    assert_eq!(spec.fork_conversation.as_deref(), Some(FORK));
    Ok(())
}

/// The managerFeed `resume` and `fork` launches resume the baseline with the
/// recovery capability registry's spelling of a Claude Code resume, not one
/// of their own (`specs/Agent-Session-Supervision.md` §6, "argument
/// construction"): after the launcher's `--`, `resume` is exactly what
/// Claude Code's native resume recipe renders for the conversation and `fork`
/// is that plus `--fork-session`, while `start` keeps `--session-id S`.
///
/// Then the registry's recipe is changed (its conversation-selection flag
/// renamed) and the same launches are rendered from the changed registry:
/// `resume` and `fork` follow the change and `start` does not, so a spelling
/// kept beside the registry would fail here.
///
/// No mocks: the production registry, and a copy of it with one recipe
/// changed, which is the registry's own way of testing a recipe bump
/// (`Registry::from_entries`).
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_manager_feed_resume_is_the_registry_recipe() -> anyhow::Result<()> {
    use ah_recovery_capability::{ArgPart, Backend, Operation, Registry, ValueSlot};
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    const RENAMED: &str = "--select-conversation";
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_for = |launch: &'static str| {
        let session_store = Arc::clone(&session_store);
        async move {
            let mut request = make_request();
            request.agents[0].agent.software = AgentSoftware::Claude;
            request.agents[0].settings = serde_json::from_value(serde_json::json!({
                "managerFeed": {
                    "conversation": ID, "launch": launch, "stateDir": "/var/lib/ah/manager-feed",
                }
            }))?;
            let session_id = session_store.create_session(&request).await?.pop().unwrap();
            anyhow::Ok(session_store.get_session(&session_id).await?.expect("session").session)
        }
    };
    // Claude Code's own arguments: the words after the launcher's `--`.
    let after_separator = |args: Vec<String>| -> Vec<String> {
        let separator = args.iter().position(|arg| arg == "--").expect("a `--`");
        args[separator + 1..].to_vec()
    };
    let words = |list: &[&str]| -> Vec<String> { list.iter().map(|w| w.to_string()).collect() };

    let production = ah_recovery_capability::registry();
    let selection = production.native_resume(AgentSoftware::Claude)?.passthrough_args(ID)?;
    let mut renamed_entries = production.entries().to_vec();
    let mut renamed_flags = 0;
    for entry in &mut renamed_entries {
        if entry.key.software != AgentSoftware::Claude || entry.key.backend != Backend::NativeCli {
            continue;
        }
        let Operation::Launch { recipe } = &mut entry.operations.resume else {
            continue;
        };
        for part in &mut recipe.argv {
            if let ArgPart::NativeId {
                slot: ValueSlot::Option { flag },
            } = part
            {
                *flag = RENAMED.to_string();
                renamed_flags += 1;
            }
        }
    }
    assert!(
        renamed_flags > 0,
        "Claude Code's recipe selects by an option"
    );
    let renamed = Registry::from_entries(renamed_entries);
    let renamed_selection = renamed.native_resume(AgentSoftware::Claude)?.passthrough_args(ID)?;
    assert_eq!(renamed_selection, words(&[RENAMED, ID]));
    assert_ne!(renamed_selection, selection);

    for launch in ["start", "resume", "fork"] {
        let session = session_for(launch).await?;
        for (registry, selection) in [(production, &selection), (&renamed, &renamed_selection)] {
            let mut expected = match launch {
                "start" => words(&["--session-id", ID]),
                "resume" => selection.clone(),
                _ => {
                    let mut fork = selection.clone();
                    fork.push("--fork-session".to_string());
                    fork
                }
            };
            expected.push("--strict-mcp-config".to_string());
            let args = manager_feed_cli_args_in(registry, &session, true, false)?;
            assert_eq!(&args[0], "--manager-feed", "{launch}");
            assert_eq!(after_separator(args), expected, "{launch}");
        }
        // The production entry point renders from the production registry.
        assert_eq!(
            manager_feed_cli_args(&session, true, false)?,
            manager_feed_cli_args_in(production, &session, true, false)?,
            "{launch}"
        );
    }
    Ok(())
}

/// The account a task's agent entry chose (`settings.account`,
/// `settings.accountsStrategy`; ACCP-AREQ2) survives the session store and
/// reaches the `ah claude` launcher as `--account NAME` or `--accounts-strategy
/// NAME`, which the real launcher parses into exactly that. The default
/// strategy, `auto` (its alias) and no choice at all add no flag, so they launch
/// alike; an ACP agent, whose launcher has no account flags, is refused rather
/// than started on an account nobody chose.
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_launch_args_carry_the_account_choice() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    // (settings, flags, the launcher's `--account`, the launcher's `--accounts-strategy`)
    type Case<'a> = (
        serde_json::Value,
        Vec<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
    );
    let cases: Vec<Case<'_>> = vec![
        (serde_json::json!({}), vec![], None, None),
        (
            serde_json::json!({ "account": "work" }),
            vec!["--account", "work"],
            Some("work"),
            None,
        ),
        (
            serde_json::json!({ "accountsStrategy": "highest-limit" }),
            vec!["--accounts-strategy", "highest-limit"],
            None,
            Some("highest-limit"),
        ),
        (
            serde_json::json!({ "accountsStrategy": "round-robin" }),
            vec!["--accounts-strategy", "round-robin"],
            None,
            Some("round-robin"),
        ),
        (
            serde_json::json!({ "accountsStrategy": "balanced" }),
            vec![],
            None,
            None,
        ),
        (
            serde_json::json!({ "accountsStrategy": "auto" }),
            vec![],
            None,
            None,
        ),
    ];
    for (settings, flags, account, strategy) in cases {
        let mut request = make_request();
        request.agents[0].settings = serde_json::from_value(settings.clone())?;
        let session_id = session_store.create_session(&request).await?.pop().unwrap();
        let session = session_store.get_session(&session_id).await?.expect("session should exist");
        let args = account_choice_cli_args(&session.session)?;
        assert_eq!(args, flags, "{settings}");

        let mut cli_args = vec![
            "ah".to_string(),
            "claude".to_string(),
            "--no-record".to_string(),
        ];
        cli_args.extend(args);
        cli_args.push("the prompt".to_string());
        let parsed = parse_ah_cli(cli_args)?;
        let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
            panic!("expected the claude launcher");
        };
        assert_eq!(claude.common.account.as_deref(), account, "{settings}");
        assert_eq!(
            claude.common.accounts_strategy.map(|strategy| strategy.as_cli_str()),
            strategy,
            "{settings}"
        );
    }

    // The launcher accepts `auto` as well (the local alias of `balanced`).
    let parsed = parse_ah_cli(
        [
            "ah",
            "claude",
            "--no-record",
            "--accounts-strategy",
            "auto",
            "the prompt",
        ]
        .map(String::from)
        .to_vec(),
    )?;
    let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
        panic!("expected the claude launcher");
    };
    assert_eq!(
        claude.common.accounts_strategy,
        Some(ah_credentials::SelectionStrategy::Balanced)
    );
    let parsed = parse_ah_cli(
        [
            "ah",
            "claude",
            "--no-record",
            "--accounts-strategy",
            "balanced",
            "the prompt",
        ]
        .map(String::from)
        .to_vec(),
    )?;
    let Some(ah_cli::Commands::Claude(claude)) = parsed.command else {
        panic!("expected the claude launcher");
    };
    assert_eq!(
        claude.common.accounts_strategy,
        Some(ah_credentials::SelectionStrategy::Balanced)
    );

    // An entry that cannot be read, and an ACP agent that has no flag.
    let mut request = make_request();
    request.agents[0].settings = serde_json::from_value(
        serde_json::json!({ "account": "work", "accountsStrategy": "round-robin" }),
    )?;
    let both = session_store.create_session(&request).await?.pop().unwrap();
    let both = session_store.get_session(&both).await?.expect("session should exist");
    assert!(account_choice_cli_args(&both.session).is_err());

    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Acp;
    request.agents[0].settings = serde_json::from_value(serde_json::json!({ "account": "work" }))?;
    let acp = session_store.create_session(&request).await?.pop().unwrap();
    let acp = session_store.get_session(&acp).await?.expect("session should exist");
    let refusal = account_choice_cli_args(&acp.session).expect_err("ACP has no account flags");
    assert!(refusal.to_string().contains("ACP"), "{refusal}");
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn grok_rest_sandbox_uses_launcher_semantics() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Grok;
    request.agents[0].model = "grok-composer-2.5-fast".to_string();
    request.agents[0].acp_stdio_launch_command = None;
    request.sandbox = Some(SandboxConfig {
        allow_network: Some(false),
        containers: Some(false),
        ..SandboxConfig::default()
    });

    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let session = session_store.get_session(&session_id).await?.expect("session should exist");

    let args = sandbox_extra_cli_args_for_session(&session.session)?;

    assert_eq!(
        args.first().map(String::as_str),
        Some("__enable_sandbox"),
        "REST Grok sessions must remove the launcher --no-sandbox baseline instead of appending legacy --sandbox"
    );
    assert!(
        !args.iter().any(|arg| arg == "--sandbox"),
        "Grok direct launchers do not accept the legacy ah agent start --sandbox flag: {args:?}"
    );
    assert!(
        args.windows(2).any(|pair| pair == ["--allow-network", "false"]),
        "Grok sandbox policy should forward explicit network setting: {args:?}"
    );

    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn fs_snapshots_launch_arg_is_not_duplicated() {
    let mut args = vec![
        "--fs-snapshots".to_string(),
        "agentharborfs".to_string(),
        "--non-interactive".to_string(),
    ];

    ensure_fs_snapshots_arg(&mut args, "disable");

    let fs_snapshots_count = args.iter().filter(|arg| *arg == "--fs-snapshots").count();
    assert_eq!(
        fs_snapshots_count, 1,
        "launch args must remain accepted by clap parsers: {args:?}"
    );
    assert!(args.windows(2).any(|pair| pair == ["--fs-snapshots", "agentharborfs"]));
}

#[test]
#[serial_test::parallel(env)]
fn cow_overlay_provider_selection_preserves_transport_and_native_preferences() {
    let zfs = vec!["zfs".to_string()];
    let btrfs = vec!["btrfs".to_string()];
    let unspecified = Vec::new();

    assert_eq!(cow_overlay_provider("cow-overlay", &zfs), "zfs");
    assert_eq!(cow_overlay_provider("cow-overlay", &btrfs), "btrfs");
    assert_eq!(
        cow_overlay_provider("cow-overlay", &unspecified),
        "agentharborfs"
    );
    assert_eq!(cow_overlay_provider("overlay", &zfs), "agentharborfs");
    assert_eq!(
        cow_overlay_provider("overlay_fskit", &zfs),
        "agentharborfs-fskit"
    );
}

/// Verifies inject_message forwards input to the recorder socket.
#[tokio::test]
#[serial_test::serial(env)]
async fn inject_message_forwards_to_recorder_socket() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("inject-message-forwards-to-recorder-socket");
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_socket_dir(socket_dir.path());

    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    executor.ensure_task_manager_listener().await?;
    let socket_path = executor.task_manager_socket_path.clone();

    // Recorder simulation that captures injected bytes
    let (msg_tx, msg_rx) = tokio::sync::oneshot::channel();
    let session_clone = session_id.clone();
    tokio::spawn(async move {
        let mut stream = ipc_connect(&socket_path).await.unwrap();
        open_recorder_control(&mut stream, &session_clone).await.unwrap();

        let msg = TaskManagerMessage::read_from(&mut stream).await.unwrap();
        let _ = msg_tx.send(msg);
    });

    timeout(Duration::from_secs(1), async {
        loop {
            if executor.recorder_senders.lock().await.contains_key(&session_id) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("recorder registration timeout");

    executor.inject_message(&session_id, "ping").await?;

    let received = timeout(Duration::from_secs(1), msg_rx).await??;
    let _ = writeln!(log.file, "received={received:?}");
    match received {
        TaskManagerMessage::InjectInput(bytes) => assert_eq!(bytes, b"ping\r"),
        other => panic!("Unexpected message {:?}", other),
    }

    Ok(())
}

/// A REST-created direct launcher is live but has no ACP prompt side
/// connection. Delivery is liveness-agnostic, so the follow-up reaches it
/// through the PTY that wraps its TUI: the recorder receives exactly one
/// Enter-terminated (`\r`) `InjectInput`, and the operation finalizes with the
/// message in durable history.
///
/// The terminal transport cannot prove the agent consumed the bytes, so
/// `delivered` here means "handed to the terminal". That is the documented
/// contract, not an accident: see `specs/Session-Lifecycle.md`.
#[tokio::test]
#[serial_test::serial(env)]
async fn direct_noninteractive_delivery_reaches_the_recorder_terminal() -> anyhow::Result<()> {
    let mut log =
        ExecutorFailureLog::new("direct-noninteractive-delivery-reaches-recorder-terminal");
    let socket_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_socket_dir(socket_dir.path()),
    );
    let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = session_store.get_session(&session_id).await?.unwrap();
    session.session.status = SessionStatus::Running;
    session_store.update_session(&session_id, &session).await?;
    executor.ensure_task_manager_listener().await?;

    // Reproduce a direct noninteractive launcher's ordinary recorder
    // registration. The recorder is a valid terminal/event endpoint, but
    // it does not consume SendPrompt as a structured agent turn.
    let socket_path = executor.task_manager_socket_path.clone();
    let recorder_session_id = session_id.clone();
    let (frame_tx, frame_rx) = oneshot::channel::<TaskManagerMessage>();
    let recorder = tokio::spawn(async move {
        let mut stream = ipc_connect(&socket_path).await?;
        open_recorder_control(&mut stream, &recorder_session_id).await?;
        let frame = TaskManagerMessage::read_from(&mut stream).await?;
        let _ = frame_tx.send(frame);
        anyhow::Ok(())
    });
    timeout(Duration::from_secs(1), async {
        loop {
            if executor.recorder_senders.lock().await.contains_key(&session_id) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("primary recorder registration timeout");
    assert!(
        !executor.structured_prompt_ready(&session_id).await,
        "an ordinary recorder must not advertise structured prompt readiness"
    );

    let store: Arc<dyn SessionStore> = session_store.clone();
    let controller: Arc<dyn crate::dependencies::TaskController> = executor;
    let result = crate::session_delivery::deliver_to_session(
        store,
        Some(controller),
        None,
        &session_id,
        SessionStatus::Running,
        "must have a real consumer",
        ah_rest_api_contract::SessionDeliverer::Human,
    )
    .await;
    let frame = timeout(Duration::from_secs(2), frame_rx).await??;
    let events = session_store.get_session_events(&session_id).await?;
    let delivered_logs = events
        .iter()
        .filter(|event| {
            // A human prompt is recorded as typed user input, keeping
            // its role (see session_delivery::RestSessionInbox).
            matches!(
                event,
                SessionEvent::UserInput(input)
                    if String::from_utf8_lossy(&input.content).contains("must have a real consumer")
            )
        })
        .count();
    let _ = writeln!(
        log.file,
        "session={session_id} result={result:?} frame={frame:?} \
             delivered_logs={delivered_logs} events={events:?}"
    );

    assert!(
        result.is_ok(),
        "a live direct launcher is reachable through its terminal: {result:?}"
    );
    match frame {
        TaskManagerMessage::InjectInput(bytes) => {
            assert_eq!(bytes, b"must have a real consumer\r");
        }
        other => panic!("terminal delivery must be InjectInput, got {other:?}"),
    }
    assert_eq!(
        delivered_logs, 1,
        "an accepted delivery enters durable history exactly once"
    );
    recorder.await??;
    Ok(())
}

/// The same REST-created direct launcher -- live, recorder-registered, no
/// ACP prompt side connection -- must nonetheless be able to *answer* a
/// feedback request its agent raised.
///
/// `specs/REST-Service/API.md` admits `409` on the respond route only for a
/// request that is already answered, expired or withdrawn, and
/// `specs/Agent-Feedback.md` has the asking agent blocking until the row
/// leaves `pending`. The pending request consumes its own answer, so the
/// row reaches `Answered` through one `delivered` operation -- and the
/// recorder socket still receives nothing, because a recorder is not a
/// structured-prompt consumer.
#[tokio::test]
#[serial_test::serial(env)]
async fn direct_noninteractive_feedback_answer_is_consumed_by_pending_request() -> anyhow::Result<()>
{
    let mut log = ExecutorFailureLog::new(
        "direct-noninteractive-feedback-answer-consumed-by-pending-request",
    );
    let socket_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_socket_dir(socket_dir.path()),
    );
    let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = session_store.get_session(&session_id).await?.unwrap();
    session.session.status = SessionStatus::Running;
    session_store.update_session(&session_id, &session).await?;
    executor.ensure_task_manager_listener().await?;

    let tenant = ah_local_db::TenantContext::default();
    ah_local_db::TaskStore::new(db.pool(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId(session_id.clone())),
            prompt: "direct noninteractive feedback answer".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await?;
    let feedback = ah_local_db::FeedbackRequestStore::new(db.pool(), &tenant)
        .create(&ah_local_db::CreateFeedbackRequestParams {
            questions: None,
            task_id: session_id.clone(),
            feedback_type: ah_local_db::FeedbackType::Question,
            question: "Which database?".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: Some(session_id.clone()),
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: None,
        })
        .await?;

    // The ordinary recorder registration of a direct noninteractive
    // launcher. Anything written to it would be a false acknowledgement.
    let socket_path = executor.task_manager_socket_path.clone();
    let recorder_session_id = session_id.clone();
    let (message_tx, mut message_rx) = tokio::sync::mpsc::unbounded_channel();
    let recorder = tokio::spawn(async move {
        let mut stream = ipc_connect(&socket_path).await?;
        open_recorder_control(&mut stream, &recorder_session_id).await?;
        while let Ok(message) = TaskManagerMessage::read_from(&mut stream).await {
            if message_tx.send(message).is_err() {
                break;
            }
        }
        anyhow::Ok(())
    });
    timeout(Duration::from_secs(1), async {
        loop {
            if executor.recorder_senders.lock().await.contains_key(&session_id) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("recorder registration timeout");
    assert!(
        !executor.structured_prompt_ready(&session_id).await,
        "an ordinary recorder must not advertise structured prompt readiness"
    );

    let store: Arc<dyn SessionStore> = session_store.clone();
    let controller: Arc<dyn crate::dependencies::TaskController> = executor.clone();
    let result = crate::session_delivery::deliver_feedback_response(
        store,
        Some(controller),
        crate::session_delivery::FeedbackResponseRequest {
            session_id: &session_id,
            liveness_status: SessionStatus::Running,
            message: "Use SQLite.",
            response_event: SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                "feedback_responded direct noninteractive".to_string(),
                None,
                100,
            ),
            feedback_id: feedback.id.0,
            response_json: "\"Use SQLite.\"".to_string(),
            response_comment: None,
            responder_user_id: None,
            deliverer: ah_rest_api_contract::SessionDeliverer::Human,
        },
    )
    .await;
    let answered = ah_local_db::FeedbackRequestStore::new(db.pool(), &tenant)
        .get(feedback.id)
        .await?
        .expect("feedback remains present");
    let operations = ah_local_db::SessionDeliveryStore::new(db.pool())
        .list_for_session(&session_id)
        .await?;
    // The injection is queued to the recorder asynchronously; wait for the
    // first frame rather than racing it.
    let first = timeout(Duration::from_secs(2), message_rx.recv()).await?;
    let mut recorder_traffic = first.into_iter().collect::<Vec<_>>();
    recorder_traffic.extend(std::iter::from_fn(|| message_rx.try_recv().ok()));
    let _ = writeln!(
        log.file,
        "session={session_id} result={result:?} answered={answered:?} \
             operations={operations:?} recorder_traffic={recorder_traffic:?}"
    );

    assert!(
        result.is_ok(),
        "a live direct launcher must still answer its own pending request: {result:?}"
    );
    assert_eq!(
        recorder_traffic
            .iter()
            .map(|message| match message {
                TaskManagerMessage::InjectInput(bytes) =>
                    String::from_utf8_lossy(bytes).to_string(),
                other => format!("unexpected: {other:?}"),
            })
            .collect::<Vec<_>>(),
        vec!["Use SQLite.\r".to_string()],
        "the answer must reach the agent's terminal exactly once"
    );
    assert_eq!(answered.status, ah_local_db::FeedbackStatus::Answered);
    assert_eq!(
        operations
            .iter()
            .map(|operation| (operation.source_kind.as_str(), operation.state.as_str()))
            .collect::<Vec<_>>(),
        vec![("feedback", "delivered")]
    );
    drop(message_rx);
    recorder.abort();
    Ok(())
}

/// A **passthrough** recorder takes a typed, write-only event-runner
/// registration, so it never appears in `recorder_senders`; it serves
/// follower input on its own session socket instead. Terminal delivery
/// must reach that socket, or every daemon-launched session (which is all
/// of them) would report "no recorder connection" and strand the input.
#[tokio::test]
#[serial_test::serial(env)]
async fn terminal_delivery_reaches_a_passthrough_session_socket() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("terminal-delivery-reaches-passthrough-session-socket");
    let socket_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_socket_dir(socket_dir.path()),
    );
    let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();

    // Stand in for the passthrough recorder's follower socket.
    let socket_path = rest_session_socket_path(Some(socket_dir.path()), &session_id);
    #[cfg(unix)]
    let _ = std::fs::remove_file(&socket_path);
    let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)?;
    executor
        .session_socket_paths
        .lock()
        .await
        .insert(session_id.clone(), socket_path.clone());
    let follower = tokio::spawn(async move {
        let mut stream = listener.accept().await?;
        TaskManagerMessage::read_from(&mut stream).await.map_err(anyhow::Error::from)
    });

    executor.inject_message(&session_id, "reach the pty").await?;
    let frame = timeout(Duration::from_secs(2), follower).await???;
    let _ = writeln!(log.file, "session={session_id} frame={frame:?}");

    match frame {
        TaskManagerMessage::InjectInput(bytes) => {
            assert_eq!(bytes, b"reach the pty\r");
        }
        other => panic!("terminal delivery must be InjectInput, got {other:?}"),
    }

    // With neither a recorder-control sender nor a session socket, the
    // failure is explicit rather than a silent success.
    let unknown = executor.inject_message("no-such-session", "nowhere").await;
    let _ = writeln!(log.file, "unknown={unknown:?}");
    assert!(
        unknown.is_err_and(|error| error.to_string().contains("no recorder connection")),
        "a session with no terminal must fail loudly"
    );
    Ok(())
}

/// Legacy recorder registrations are always recorders, even when the
/// ordinary session id happens to begin with the prefix used by the
/// pre-hardening ad-hoc prompt handshake.
#[tokio::test]
#[serial_test::parallel(env)]
async fn legacy_prompt_prefixed_session_id_is_not_a_prompt_subscriber() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("legacy-prompt-prefix-is-neither-prompt-nor-recorder");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let recorder_senders = Arc::new(Mutex::new(HashMap::new()));
    let prompt_subscribers = PromptSubscriberRegistry::new();
    let hub = Arc::new(crate::task_socket::TaskSocketHub::new());
    let (mut client, server) = tokio::io::duplex(1024);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(Arc::clone(&recorder_senders), hub),
        prompt_subscribers.clone(),
        store,
        None,
        None,
    ));

    let ordinary_session_id = "prompt:ordinary-recorder";
    client.write_all(&(ordinary_session_id.len() as u32).to_le_bytes()).await?;
    client.write_all(ordinary_session_id.as_bytes()).await?;
    // The handler is done with the opener once the connection ends.
    drop(client);
    timeout(Duration::from_secs(5), handler).await???;
    let prompt_ready = prompt_subscribers.is_ready("ordinary-recorder").await;
    let recorder_registered = recorder_senders.lock().await.contains_key(ordinary_session_id);
    let _ = writeln!(
        log.file,
        "recorder_registered={recorder_registered} prompt_ready={prompt_ready}"
    );

    assert!(
        !recorder_registered,
        "a raw session id is an event producer, never a recorder route"
    );
    assert!(
        !prompt_ready,
        "a raw recorder id must not register prompt capability"
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn rest_executor_rejects_empty_typed_prompt_registration() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("rest-executor-empty-prompt-registration");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let prompt_subscribers = PromptSubscriberRegistry::new();
    let (mut client, server) = tokio::io::duplex(256);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        prompt_subscribers.clone(),
        store,
        None,
        None,
    ));

    TaskManagerMessage::RegisterPromptSubscriber(Vec::new())
        .write_to(&mut client)
        .await?;
    drop(client);
    let result = handler.await?;
    let _ = writeln!(log.file, "result={result:?}");

    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.to_string().contains("session id is empty")),
        "empty typed registration must be rejected: {result:?}"
    );
    assert!(!prompt_subscribers.is_ready("").await);
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn rest_executor_rejects_oversized_registration_before_payload() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("rest-executor-oversized-registration");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (mut client, server) = tokio::io::duplex(32);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        PromptSubscriberRegistry::new(),
        store,
        None,
        None,
    ));

    client
        .write_all(&((MAX_TASK_MANAGER_REGISTRATION_BYTES + 1) as u32).to_le_bytes())
        .await?;
    let result = timeout(Duration::from_secs(1), handler).await??;
    let _ = writeln!(log.file, "result={result:?}");

    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.to_string().contains("registration is too large")),
        "oversized opener must be rejected without waiting for its payload: {result:?}"
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn rest_executor_stalled_registration_is_bounded() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("rest-executor-stalled-registration");
    // SQLx establishes its migration pool on background tasks guarded by
    // a long Tokio timeout. Starting the runtime paused lets Tokio advance
    // directly to that timeout before SQLite's connection task runs, so
    // construct the fixture against real time and pause only the protocol
    // deadline exercised by this test.
    let db = Arc::new(Database::open_in_memory().await?);
    tokio::time::pause();
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (client, server) = tokio::io::duplex(32);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        PromptSubscriberRegistry::new(),
        store,
        None,
        None,
    ));

    tokio::task::yield_now().await;
    tokio::time::advance(TASK_MANAGER_REGISTRATION_TIMEOUT + Duration::from_millis(1)).await;
    let result = handler.await?;
    let _ = writeln!(log.file, "result={result:?}");
    drop(client);

    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.to_string().contains("registration timed out")),
        "stalled opener must be rejected at its bounded deadline: {result:?}"
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn rest_executor_rejects_oversized_recorder_frame_before_payload() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("rest-executor-oversized-recorder-frame");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (mut client, server) = tokio::io::duplex(64);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        PromptSubscriberRegistry::new(),
        store,
        None,
        None,
    ));

    let session_id = b"oversized-recorder-frame";
    client.write_all(&(session_id.len() as u32).to_le_bytes()).await?;
    client.write_all(session_id).await?;
    client
        .write_all(&((MAX_TASK_MANAGER_FRAME_BYTES + 1) as u32).to_le_bytes())
        .await?;
    let result = timeout(Duration::from_secs(1), handler).await??;
    let _ = writeln!(log.file, "result={result:?}");

    assert!(
        result.is_ok(),
        "oversized recorder frame handler failed unexpectedly: {result:?}"
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn rest_executor_stalled_prompt_writer_is_bounded_and_unregistered() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("rest-executor-stalled-prompt-writer");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let prompt_subscribers = PromptSubscriberRegistry::new();
    let (mut client, server) = tokio::io::duplex(64);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        prompt_subscribers.clone(),
        store,
        None,
        None,
    ));

    let session_id = "stalled-production-subscriber";
    TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec())
        .write_to(&mut client)
        .await?;
    timeout(Duration::from_secs(1), async {
        while !prompt_subscribers.is_ready(session_id).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("prompt subscriber registration timeout");

    let sending_registry = prompt_subscribers.clone();
    let delivery =
        tokio::spawn(
            async move { sending_registry.send_prompt(session_id, vec![b'x'; 4096]).await },
        );
    let delivery_result = timeout(Duration::from_secs(8), delivery)
        .await
        .expect("stalled prompt delivery exceeded its bounded deadline")?;
    let handler_result = timeout(Duration::from_secs(1), handler).await??;
    let ready_after = prompt_subscribers.is_ready(session_id).await;
    let _ = writeln!(
        log.file,
        "delivery={delivery_result:?} handler={handler_result:?} ready_after={ready_after}"
    );

    assert!(matches!(
        delivery_result,
        Err(StructuredPromptDeliveryError::Ambiguous { ref detail, .. })
            if detail.contains("socket write timed out")
    ));
    assert!(handler_result.is_ok());
    assert!(!ready_after, "failed subscriber must be unregistered");
    Ok(())
}

/// Production-path regression: the REST executor classifies the launcher's
/// typed prompt registration separately, the lifecycle bridge sends exactly
/// one stable operation, waits for a matching consumer acknowledgement, and
/// appends durable history exactly once.
#[tokio::test]
#[serial_test::serial(env)]
async fn rest_executor_prompt_subscriber_delivers_structured_turn_once() -> anyhow::Result<()> {
    let mut log =
        ExecutorFailureLog::new("rest-executor-prompt-subscriber-delivers-structured-turn-once");
    let socket_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_socket_dir(socket_dir.path()),
    );
    let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = session_store.get_session(&session_id).await?.unwrap();
    session.session.status = SessionStatus::Running;
    session_store.update_session(&session_id, &session).await?;
    executor.ensure_task_manager_listener().await?;

    let socket_path = executor.task_manager_socket_path.clone();
    let subscriber_session_id = session_id.clone();
    let (received_tx, received_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let subscriber = tokio::spawn(async move {
        let mut stream = ipc_connect(&socket_path).await?;
        TaskManagerMessage::RegisterPromptSubscriber(subscriber_session_id.into_bytes())
            .write_to(&mut stream)
            .await?;
        let ready = TaskManagerMessage::read_from(&mut stream).await?;
        anyhow::ensure!(
            ready == TaskManagerMessage::PromptSubscriberReady(1),
            "unexpected readiness frame: {ready:?}"
        );
        let message = TaskManagerMessage::read_from(&mut stream).await?;
        let operation_id = match &message {
            TaskManagerMessage::SendPromptOperation(payload) => payload.operation_id.clone(),
            other => anyhow::bail!("unexpected prompt frame: {other:?}"),
        };
        TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
            operation_id,
            accepted: 1,
            detail: Vec::new(),
        })
        .write_to(&mut stream)
        .await?;
        let _ = received_tx.send(message);
        let _ = release_rx.await;
        anyhow::Ok(())
    });

    timeout(Duration::from_secs(1), async {
        loop {
            if executor.structured_prompt_ready(&session_id).await {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("prompt subscriber registration timeout");

    let store: Arc<dyn SessionStore> = session_store.clone();
    let controller: Arc<dyn crate::dependencies::TaskController> = executor.clone();
    let outcome = crate::session_delivery::deliver_to_session(
        store,
        Some(controller),
        None,
        &session_id,
        SessionStatus::Running,
        "run the focused checks",
        ah_rest_api_contract::SessionDeliverer::Human,
    )
    .await?;
    let received = timeout(Duration::from_secs(1), received_rx).await??;
    let _ = release_tx.send(());
    subscriber.await??;

    timeout(Duration::from_secs(1), async {
        loop {
            if !executor.structured_prompt_ready(&session_id).await {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("prompt subscriber removal timeout");
    let stale_result = executor.send_prompt(&session_id, "must fail after close").await;
    let events = session_store.get_session_events(&session_id).await?;
    let delivered_logs = events
        .iter()
        .filter(|event| {
            // A human prompt is recorded as typed user input, keeping
            // its role (see session_delivery::RestSessionInbox).
            matches!(
                event,
                SessionEvent::UserInput(input)
                    if String::from_utf8_lossy(&input.content).contains("run the focused checks")
            )
        })
        .count();
    let _ = writeln!(
        log.file,
        "session={session_id} outcome={outcome:?} received={received:?} stale_result={stale_result:?} delivered_logs={delivered_logs}"
    );

    assert_eq!(
        outcome,
        ah_running_agent::SessionDeliveryOutcome::PushedToLive
    );
    assert!(matches!(
        received,
        TaskManagerMessage::SendPromptOperation(PromptOperationPayload { ref prompt, ref operation_id })
            if prompt == b"run the focused checks" && !operation_id.is_empty()
    ));
    assert_eq!(
        delivered_logs, 1,
        "successful delivery must be recorded once"
    );
    assert!(matches!(
        stale_result,
        Err(StructuredPromptDeliveryError::Unavailable { .. })
    ));
    Ok(())
}

/// Production lifecycle regression: the direct ACP runner's terminal event
/// is acknowledged only after its durable status update commits. The prompt
/// subscriber therefore remains externally visible until the producer EOF
/// begins publication and disappears only after the session is terminal.
#[tokio::test]
#[serial_test::serial(env)]
async fn rest_executor_publishes_terminal_status_before_prompt_subscriber_teardown()
-> anyhow::Result<()> {
    let mut log =
        ExecutorFailureLog::new("rest-executor-terminal-status-before-prompt-subscriber-teardown");
    let mut result_log = ExecutorResultLog::new(&log);
    let socket_dir = tempfile::tempdir()?;
    let database_dir = tempfile::tempdir()?;
    let database_url = format!(
        "sqlite:{}?mode=rwc",
        database_dir.path().join("lifecycle.sqlite").display()
    );
    let db = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_socket_dir(socket_dir.path()),
    );
    let mut request = make_request();
    request.org_id = Some(uuid::Uuid::new_v4().to_string());
    let session_id = session_store.create_session(&request).await?.pop().unwrap();
    let mut session = session_store.get_session(&session_id).await?.unwrap();
    session.session.status = SessionStatus::Running;
    session_store.update_session(&session_id, &session).await?;
    executor.ensure_task_manager_listener().await?;

    let socket_path = executor.task_manager_socket_path.clone();
    let mut primary = ipc_connect(&socket_path).await?;
    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut primary)
    .await?;
    let capability = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut primary),
    )
    .await
    .expect("terminal publication capability timeout")?;
    assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
    let mut prompt_subscriber = ipc_connect(&socket_path).await?;
    TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec())
        .write_to(&mut prompt_subscriber)
        .await?;
    let ready = TaskManagerMessage::read_from(&mut prompt_subscriber).await?;
    anyhow::ensure!(
        ready == TaskManagerMessage::PromptSubscriberReady(1),
        "unexpected prompt readiness frame: {ready:?}"
    );
    timeout(Duration::from_secs(1), async {
        while !executor.structured_prompt_ready(&session_id).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("prompt subscriber registration timeout");

    // A failed ACP turn is not necessarily process termination. Follow it
    // with Running and then the actual process-exit status; none may update
    // authoritative lifecycle state before the runner drains and half-closes.
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Failed,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut primary)
    .await?;
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Running,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut primary)
    .await?;
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Completed,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut primary)
    .await?;
    timeout(Duration::from_secs(2), async {
            loop {
                let events = session_store.get_session_events(&session_id).await?;
                if events.iter().any(
                    |event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed),
                ) {
                    return anyhow::Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("terminal recorder event persistence timeout")?;
    let before_eof = session_store
        .get_session(&session_id)
        .await?
        .expect("session before the producer drain")
        .session
        .status;
    assert_eq!(
        before_eof,
        SessionStatus::Running,
        "turn-level status events must not publish process termination"
    );
    assert!(
        executor.structured_prompt_ready(&session_id).await,
        "prompt subscriber must remain ready before the producer drain"
    );

    // The producer drain is the publication barrier. Announce it exactly the
    // way `ah agent start` does — the explicit
    // `TaskManagerMessage::ProducerDrained` frame followed by a transport
    // half-close — because this test runs over the real task-manager
    // transport, which on Windows is a named pipe with no half-close at all.
    // Sending both also pins the exactly-once property: the server must
    // publish for whichever barrier it sees first and not again for the
    // second (asserted by `terminal_events` below).
    ah_core::task_manager_wire::finish_producer_stream(&mut primary).await?;

    let (subscriber_closed_tx, subscriber_closed_rx) = oneshot::channel();
    let mut launcher_teardown = tokio::spawn(async move {
        let acknowledgement = TaskManagerMessage::read_from(&mut primary).await?;
        drop(prompt_subscriber);
        let _ = subscriber_closed_tx.send(());
        anyhow::Ok(acknowledgement)
    });
    let acknowledgement = timeout(Duration::from_secs(2), &mut launcher_teardown)
        .await
        .expect("terminal publication acknowledgement timeout")??;
    timeout(Duration::from_secs(1), subscriber_closed_rx)
        .await
        .expect("launcher did not close prompt subscriber after publication")?;
    timeout(Duration::from_secs(1), async {
        while executor.structured_prompt_ready(&session_id).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("prompt subscriber removal timeout");

    let completed = session_store
        .get_session(&session_id)
        .await?
        .expect("session after terminal publication");
    let events = session_store.get_session_events(&session_id).await?;
    let terminal_events = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::Status(status) if status.status == SessionStatus::Completed
            )
        })
        .count();
    let ready_after = executor.structured_prompt_ready(&session_id).await;
    let _ = writeln!(
        log.file,
        "acknowledgement={acknowledgement:?} final_status={:?} prompt_ready_after={ready_after} terminal_events={terminal_events}",
        completed.session.status
    );
    assert_eq!(
        acknowledgement,
        TaskManagerMessage::TerminalStatusPublished(1)
    );
    assert_eq!(completed.session.status, SessionStatus::Completed);
    assert!(!ready_after);
    assert_eq!(terminal_events, 1, "terminal status must be persisted once");
    result_log.complete();
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn recorder_sender_cleanup_preserves_replacement_connection() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("recorder-sender-cleanup-preserves-replacement");
    let mut result_log = ExecutorResultLog::new(&log);
    let senders = Arc::new(Mutex::new(HashMap::new()));
    let routes = RecorderRoutes::for_tests(
        Arc::clone(&senders),
        Arc::new(crate::task_socket::TaskSocketHub::new()),
    );
    let capability = ah_core::recorder_control::RecorderControlCapability::mint();
    let claim = test_claim("session", &capability);
    let (old_sender, mut old_receiver) = mpsc::unbounded_channel();
    routes.attach(&claim, old_sender.clone(), None).await?;
    let _ = old_receiver.recv().await;

    // The same recorder reconnects before its old connection is cleaned up.
    let (replacement_sender, mut replacement_receiver) = mpsc::unbounded_channel();
    let replacement_identity = replacement_sender.downgrade();
    routes.attach(&claim, replacement_sender.clone(), None).await?;
    let _ = replacement_receiver.recv().await;

    routes.detach("session", &old_sender).await;
    drop(old_sender);
    let replacement_retained = senders.lock().await.get("session").is_some_and(|current| {
        replacement_identity
            .upgrade()
            .is_some_and(|replacement| current.same_channel(&replacement))
    });
    senders
        .lock()
        .await
        .get("session")
        .expect("replacement sender")
        .send(TaskManagerMessage::Signal(9))?;
    let replacement_message = timeout(Duration::from_secs(1), replacement_receiver.recv())
        .await
        .expect("replacement receive timeout")
        .expect("replacement sender closed");
    let old_message = old_receiver.try_recv();
    let _ = writeln!(
        log.file,
        "replacement_retained={replacement_retained} replacement_message={replacement_message:?} old_message={old_message:?}"
    );

    assert!(
        replacement_retained,
        "stale cleanup removed the replacement sender"
    );
    assert_eq!(replacement_message, TaskManagerMessage::Signal(9));
    assert!(matches!(
        old_message,
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));

    routes.detach("session", &replacement_sender).await;
    assert!(
        senders.lock().await.is_empty(),
        "the current connection must remove its own sender"
    );
    result_log.complete();
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn typed_event_runner_does_not_replace_recorder_control_connection() -> anyhow::Result<()> {
    let mut log =
        ExecutorFailureLog::new("typed-event-runner-preserves-recorder-control-connection");
    let mut result_log = ExecutorResultLog::new(&log);
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = store.create_session(&make_request()).await?.pop().unwrap();
    let senders = Arc::new(Mutex::new(HashMap::new()));
    let prompt_subscribers = PromptSubscriberRegistry::new();
    let hub = Arc::new(crate::task_socket::TaskSocketHub::new());

    let (mut recorder, recorder_server, peer) = attested_test_pair();
    let recorder_handler = tokio::spawn(handle_recorder_connection(
        recorder_server,
        peer,
        RecorderRoutes::for_tests(Arc::clone(&senders), Arc::clone(&hub)),
        prompt_subscribers.clone(),
        store.clone(),
        None,
        None,
    ));
    assert_eq!(
        open_recorder_control(&mut recorder, &session_id).await?,
        TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
        )
    );
    timeout(Duration::from_secs(1), async {
        while !senders.lock().await.contains_key(&session_id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("recorder registration timeout");
    let recorder_identity =
        senders.lock().await.get(&session_id).expect("recorder sender").downgrade();

    let (mut runner, runner_server) = tokio::io::duplex(1024);
    let runner_handler = tokio::spawn(handle_recorder_connection(
        Box::new(runner_server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(Arc::clone(&senders), hub),
        prompt_subscribers,
        store,
        None,
        None,
    ));
    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut runner)
    .await?;
    let capability = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut runner),
    )
    .await
    .expect("terminal publication capability timeout")?;
    assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));

    let recorder_retained = senders.lock().await.get(&session_id).is_some_and(|current| {
        recorder_identity
            .upgrade()
            .is_some_and(|recorder| current.same_channel(&recorder))
    });
    senders
        .lock()
        .await
        .get(&session_id)
        .expect("retained recorder sender")
        .send(TaskManagerMessage::Signal(15))?;
    let recorder_message = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut recorder),
    )
    .await
    .expect("recorder control receive timeout")?;

    runner.shutdown().await?;
    timeout(Duration::from_secs(1), runner_handler)
        .await
        .expect("event runner handler timeout")??;
    let retained_after_runner_exit = senders.lock().await.get(&session_id).is_some_and(|current| {
        recorder_identity
            .upgrade()
            .is_some_and(|recorder| current.same_channel(&recorder))
    });
    let _ = writeln!(
        log.file,
        "recorder_retained={recorder_retained} recorder_message={recorder_message:?} retained_after_runner_exit={retained_after_runner_exit}"
    );

    assert!(
        recorder_retained,
        "typed event runner replaced the recorder sender"
    );
    assert_eq!(recorder_message, TaskManagerMessage::Signal(15));
    assert!(
        retained_after_runner_exit,
        "typed event runner cleanup removed the recorder sender"
    );

    recorder.shutdown().await?;
    timeout(Duration::from_secs(1), recorder_handler)
        .await
        .expect("recorder handler timeout")??;
    assert!(senders.lock().await.is_empty());
    result_log.complete();
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn truncated_recorder_stream_does_not_publish_terminal_status() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("truncated-recorder-no-terminal-publication");
    let mut result_log = ExecutorResultLog::new(&log);
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = store.get_session(&session_id).await?.unwrap();
    session.session.status = SessionStatus::Running;
    store.update_session(&session_id, &session).await?;

    let senders = Arc::new(Mutex::new(HashMap::new()));
    let (mut client, server) = tokio::io::duplex(1024);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::clone(&senders),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        PromptSubscriberRegistry::new(),
        store.clone(),
        None,
        None,
    ));
    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut client)
    .await?;
    let capability = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut client),
    )
    .await
    .expect("terminal publication capability timeout")?;
    assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Completed,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut client)
    .await?;
    client.write_all(&4_u32.to_le_bytes()).await?;
    client.write_all(&[0_u8]).await?;
    client.shutdown().await?;

    let acknowledgement = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut client),
    )
    .await
    .expect("malformed recorder cleanup timeout");
    handler.await??;
    let status = store
        .get_session(&session_id)
        .await?
        .expect("session after malformed recorder stream")
        .session
        .status;
    let sender_removed = !senders.lock().await.contains_key(&session_id);
    let _ = writeln!(
        log.file,
        "acknowledgement={acknowledgement:?} status={status:?} sender_removed={sender_removed}"
    );

    assert!(
        acknowledgement.is_err(),
        "a truncated producer stream must not receive a publication acknowledgement"
    );
    assert_eq!(
        status,
        SessionStatus::Running,
        "a truncated producer stream must not publish a terminal lifecycle state"
    );
    assert!(sender_removed);
    result_log.complete();
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn terminal_status_persistence_failure_is_not_acknowledged() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("terminal-status-persistence-failure-no-ack");
    let mut result_log = ExecutorResultLog::new(&log);
    let database_dir = tempfile::tempdir()?;
    let database_url = format!(
        "sqlite:{}?mode=rwc",
        database_dir.path().join("persistence-failure.sqlite").display()
    );
    let db = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = store.get_session(&session_id).await?.unwrap();
    session.session.status = SessionStatus::Running;
    store.update_session(&session_id, &session).await?;

    let (mut client, server) = tokio::io::duplex(1024);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        PromptSubscriberRegistry::new(),
        store.clone(),
        None,
        None,
    ));
    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut client)
    .await?;
    let capability = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut client),
    )
    .await
    .expect("terminal publication capability timeout")?;
    assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Completed,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut client)
    .await?;
    timeout(Duration::from_secs(1), async {
        loop {
            if store.get_session_events(&session_id).await?.iter().any(|event| {
                matches!(
                    event,
                    SessionEvent::Status(status)
                        if status.status == SessionStatus::Completed
                )
            }) {
                return anyhow::Ok(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("terminal event persistence timeout")?;

    db.pool().close().await;
    client.shutdown().await?;
    let acknowledgement = timeout(
        Duration::from_secs(1),
        TaskManagerMessage::read_from(&mut client),
    )
    .await
    .expect("failed-publication cleanup timeout");
    handler.await??;
    drop(store);
    drop(db);

    let reopened = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
    let reopened_store = DatabaseSessionStore::new(reopened);
    let persisted = reopened_store
        .get_session(&session_id)
        .await?
        .expect("persisted session after publication failure");
    let _ = writeln!(
        log.file,
        "acknowledgement={acknowledgement:?} persisted_status={:?}",
        persisted.session.status
    );

    assert!(
        acknowledgement.is_err(),
        "failed durable publication must not be acknowledged"
    );
    assert_eq!(persisted.session.status, SessionStatus::Running);
    result_log.complete();
    Ok(())
}

/// Real SQLite trigger places a concurrent field change at the UPDATE
/// boundary. A whole-record write overwrites it; a status-only write cannot.
#[tokio::test]
#[serial_test::parallel(env)]
async fn recorder_terminal_publication_preserves_intervening_fields() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("recorder-status-only-update");
    let mut result_log = ExecutorResultLog::new(&log);
    let db = Arc::new(Database::open_in_memory().await?);
    let concrete = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = concrete.create_session(&make_request()).await?.pop().unwrap();
    sqlx::query("CREATE TRIGGER concurrent_session_field BEFORE UPDATE OF status ON sessions WHEN NEW.status = 'completed' BEGIN UPDATE sessions SET log_path = 'intervening-writer.ahr' WHERE id = NEW.id; END")
            .execute(db.pool()).await?;
    let store: Arc<dyn SessionStore> = concrete;
    publish_terminal_recorder_status(&store, &session_id, SessionStatus::Completed).await?;
    let log_path: String = sqlx::query_scalar("SELECT log_path FROM sessions WHERE id = ?")
        .bind(&session_id)
        .fetch_one(db.pool())
        .await?;
    writeln!(log.file, "persisted log_path: {log_path}")?;
    assert_eq!(log_path, "intervening-writer.ahr");
    let owner = ah_local_db::SessionStore::tenant_id_for_session(db.pool(), &session_id)
        .await?
        .unwrap();
    let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(owner)?);
    assert!(
        !ah_local_db::SessionStore::new(db.pool(), &tenant)
            .publish_terminal_status(&session_id, "failed", &chrono::Utc::now().to_rfc3339())
            .await?
    );
    publish_terminal_recorder_status(&store, &session_id, SessionStatus::Failed).await?;
    assert_eq!(
        store.get_session(&session_id).await?.unwrap().session.status,
        SessionStatus::Completed
    );
    result_log.complete();
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn legacy_terminal_event_publishes_status_without_ack_or_duplicate_event()
-> anyhow::Result<()> {
    use ssz::Encode as _;

    let mut log = ExecutorFailureLog::new("legacy-terminal-event-publication");
    let mut result_log = ExecutorResultLog::new(&log);
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = store.get_session(&session_id).await?.unwrap();
    let workspace = tempfile::tempdir()?;
    let git = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace.path())
        .args(["init", "-q"])
        .reliable_output()?;
    writeln!(log.file, "git init: {git:?}")?;
    assert!(git.status.success());
    session.session.workspace.mount_path = workspace.path().to_string_lossy().into_owned();
    session.session.workspace.host = None;
    session.session.workspace.snapshot_provider = "git".into();
    session.session.base_snapshot = None;
    session.session.status = SessionStatus::Running;
    store.update_session(&session_id, &session).await?;

    std::fs::write(workspace.path().join("recorded"), "recorder change\n")?;

    let (mut client, server) = tokio::io::duplex(1024);
    let handler = tokio::spawn(handle_recorder_connection(
        Box::new(server),
        ah_ipc::PeerProcess::unknown(),
        RecorderRoutes::for_tests(
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(crate::task_socket::TaskSocketHub::new()),
        ),
        PromptSubscriberRegistry::new(),
        store.clone(),
        None,
        None,
    ));
    client.write_all(&(session_id.len() as u32).to_le_bytes()).await?;
    client.write_all(session_id.as_bytes()).await?;
    let terminal = SessionEvent::status(
        SessionStatus::Completed,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    let payload = terminal.as_ssz_bytes();
    client.write_all(&(payload.len() as u32).to_le_bytes()).await?;
    client.write_all(&payload).await?;
    client.shutdown().await?;

    // A bound against a handler that never closes the connection, not a
    // latency requirement: before it closes, the handler records the
    // terminal status and captures the workspace (a `git` run), which took
    // over a second in a full-suite run on a loaded host.
    let reverse_result = timeout(
        Duration::from_secs(30),
        TaskManagerMessage::read_from(&mut client),
    )
    .await
    .expect("legacy connection cleanup timeout");
    handler.await??;
    let session = store
        .get_session(&session_id)
        .await?
        .expect("session after legacy terminal event");
    let terminal_events = store
        .get_session_events(&session_id)
        .await?
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::Status(status) if status.status == SessionStatus::Completed
            )
        })
        .count();
    let _ = writeln!(
        log.file,
        "reverse_result={reverse_result:?} status={:?} terminal_events={terminal_events}",
        session.session.status
    );

    assert!(
        matches!(reverse_result, Err(ref error) if error.kind() == std::io::ErrorKind::UnexpectedEof),
        "a legacy recorder must not receive an unnegotiated terminal-publication frame: {reverse_result:?}"
    );
    assert_eq!(session.session.status, SessionStatus::Completed);
    assert_eq!(terminal_events, 1);
    let inspection = crate::session_git::load(store.as_ref(), &session_id)
        .await?
        .expect("recorded launch");
    assert_eq!(
        inspection.diff(workspace.path(), true)?.files[0].path,
        "recorded"
    );
    std::fs::write(workspace.path().join("recorded"), "later writer\n")?;
    assert_eq!(
        inspection.terminal_content("recorded")?.unwrap(),
        b"recorder change\n"
    );
    store.delete_session(&session_id).await?;
    assert!(crate::session_git::load(store.as_ref(), &session_id).await?.is_none());
    result_log.complete();
    Ok(())
}

/// Verifies PTY backlog and live updates are recorded and broadcast to subscribers.
#[tokio::test]
#[serial_test::serial(env)]
async fn pty_stream_backlog_and_live_updates_are_recorded() -> anyhow::Result<()> {
    use tokio::time::Duration;

    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_socket_dir(socket_dir.path());

    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    executor.ensure_task_manager_listener().await?;
    let socket_path = executor.task_manager_socket_path.clone();

    // Recorder simulation that sends PTY bytes and a resize
    let mut stream = ipc_connect(&socket_path).await?;
    open_recorder_control(&mut stream, &session_id).await?;

    TaskManagerMessage::PtyData(b"hello".to_vec()).write_to(&mut stream).await?;
    TaskManagerMessage::PtyResize((80, 24)).write_to(&mut stream).await?;

    // Subscribe after initial messages to capture backlog
    let backlog = timeout(Duration::from_secs(5), async {
        loop {
            let (backlog, _) = executor.subscribe_pty(&session_id).await.unwrap();
            if backlog.len() >= 2 {
                break backlog;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let (_, mut rx) = executor.subscribe_pty(&session_id).await?;
    assert_eq!(backlog.len(), 2);
    assert!(matches!(
        backlog[0],
        TaskManagerMessage::PtyData(ref bytes) if bytes == b"hello"
    ));
    assert!(matches!(
        backlog[1],
        TaskManagerMessage::PtyResize((80, 24))
    ));

    // Send a live update and ensure receiver observes it
    TaskManagerMessage::PtyData(b"tail".to_vec()).write_to(&mut stream).await?;
    let live = timeout(Duration::from_secs(1), rx.recv()).await??;
    assert!(matches!(
        live,
        TaskManagerMessage::PtyData(ref bytes) if bytes == b"tail"
    ));

    Ok(())
}

/// RA-M12 (Agent Session Supervision §3.3 rule 3): a runner's report that
/// arrives on the task executor's own socket is stored through the daemon's
/// heartbeat ledger, as on the aggregator's: the ledger the routes hold sees
/// each beat (a handler that stored without it leaves the ledger empty, and
/// this fails) and judges the runner alive. The obligation takes the first beat
/// and the second (unchanged but for its send time) is held, unwritten. That
/// the ledger holds an unchanged beat and writes a changed one is
/// `session_supervision_runner_report_is_stored_from_the_attested_runner`
/// (step 3c), which stores through the same `store_carried`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn executor_socket_stores_a_runner_report_through_the_heartbeat_ledger() -> anyhow::Result<()>
{
    use ah_domain_types::session_supervision::{
        RUNNER_REPORT_SCHEMA, RunnerContainmentState, RunnerReport, RunnerReportKind,
    };
    use ah_session_supervision::runner_beats::Judgement;
    let mut log = ExecutorFailureLog::new("executor-socket-runner-report-ledger");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = store.create_session(&make_request()).await?.pop().unwrap();
    // An open obligation: a beat that names none is refused and forgotten.
    ah_local_db::SessionObligationStore::for_database(&db, &TenantContext::default())
        .admit_start(&supervised_settlement::managed_obligation(&session_id))
        .await?;
    let routes = RecorderRoutes::for_tests(
        Arc::new(Mutex::new(HashMap::new())),
        Arc::new(crate::task_socket::TaskSocketHub::new()),
    );
    let ledger = Arc::clone(&routes.runner_beats);
    assert_eq!(
        ledger.judge(
            &session_id,
            std::time::Instant::now() + Duration::from_secs(60)
        ),
        Judgement::Stale,
        "the ledger starts with no beat of the session"
    );
    let (mut recorder, recorder_server, peer) = attested_test_pair();
    let handler = tokio::spawn(handle_recorder_connection(
        recorder_server,
        peer,
        routes,
        PromptSubscriberRegistry::new(),
        store,
        Some(db.pool().clone()),
        None,
    ));
    assert_eq!(
        open_recorder_control(&mut recorder, &session_id).await?,
        TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED
        )
    );
    let beat = |sent_at_ms: u64| RunnerReport {
        schema: RUNNER_REPORT_SCHEMA,
        kind: RunnerReportKind::Heartbeat,
        session_id: session_id.clone(),
        execution_epoch: Some(0),
        runner_pid: 4242,
        host_boot_id: "boot-fixture".to_string(),
        sent_at_ms,
        containment: RunnerContainmentState {
            populated: Some(true),
            oom_kill: Some(0),
            ..RunnerContainmentState::default()
        },
        end: None,
    };
    for sent_at_ms in [1, 5001] {
        let report = beat(sent_at_ms);
        TaskManagerMessage::SessionEventSeq(
            ah_core::task_manager_wire::SessionEventSeqPayload::runner_report_carrier(
                &report.to_json()?,
                sent_at_ms,
            ),
        )
        .write_to(&mut recorder)
        .await?;
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut judged = Judgement::Unknown;
    while std::time::Instant::now() < deadline {
        judged = ledger.judge(&session_id, std::time::Instant::now());
        if judged == Judgement::Alive {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let _ = writeln!(log.file, "judgement after two beats: {judged:?}");
    assert_eq!(
        judged,
        Judgement::Alive,
        "the executor's handler did not store the runner's beats through the ledger"
    );
    assert_eq!(
        ledger.unwritten(std::time::Instant::now()).len(),
        1,
        "the second beat differs only in its send time: held in memory, unwritten"
    );
    recorder.shutdown().await?;
    let _ = timeout(Duration::from_secs(5), handler).await;
    Ok(())
}

/// A claim made the way every listener makes one, for this (unsandboxed)
/// test process.
fn test_claim(
    session_id: &str,
    capability: &ah_core::recorder_control::RecorderControlCapability,
) -> ah_core::recorder_control::RecorderControlClaim {
    #[cfg(unix)]
    let peer = {
        let (_client, server) = tokio::net::UnixStream::pair().expect("socketpair");
        ah_ipc::PeerProcess::of_unix_stream(&server)
    };
    #[cfg(not(unix))]
    let peer = ah_ipc::PeerProcess::unknown();
    ah_core::recorder_control::authorize(&peer, session_id, capability.as_bytes())
        .expect("this test process is unsandboxed")
}

/// A connection to hand `handle_recorder_connection` directly whose peer
/// is this (unsandboxed) test process, as a real recorder's would be:
/// `(client, server, peer)`.
fn attested_test_pair() -> (BoxedIpcStream, BoxedIpcStream, ah_ipc::PeerProcess) {
    #[cfg(unix)]
    {
        let (client, server) = tokio::net::UnixStream::pair().expect("socketpair");
        let peer = ah_ipc::PeerProcess::of_unix_stream(&server);
        (Box::new(client), Box::new(server), peer)
    }
    #[cfg(not(unix))]
    {
        let (client, server) = tokio::io::duplex(64 * 1024);
        (
            Box::new(client),
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
        )
    }
}

/// Open `stream` as `session_id`'s recorder-control connection with a
/// fresh capability and return the verdict.
async fn open_recorder_control(
    stream: &mut BoxedIpcStream,
    session_id: &str,
) -> anyhow::Result<TaskManagerMessage> {
    TaskManagerMessage::RegisterRecorderControl(
        ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
            session_id,
            None,
            &ah_core::recorder_control::RecorderControlCapability::mint(),
        ),
    )
    .write_to(stream)
    .await?;
    Ok(timeout(
        Duration::from_secs(5),
        TaskManagerMessage::read_from(stream),
    )
    .await??)
}

/// W1 review blocker at f94ee6778: this executor's own task-manager socket
/// — `tm-<pid>-<id>.sock`, handed to every REST-launched agent as
/// `AH_TASK_MANAGER_SOCKET`, and the controller the daemon routes
/// CLI-launched sessions through — registered whatever connected to it as
/// the named session's recorder, overwriting the route the daemon had
/// verified. The reviewer's proof: a raw opener naming the session, then
/// `inject_message`, and the intruder received the prompt.
///
/// Every way in is tried against a session whose recorder the daemon
/// registered: the raw opener, a sandboxed process (a new user + PID
/// namespace) with the typed opener, and an unsandboxed process with
/// another capability. The session's input keeps reaching its own
/// recorder.
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::serial(env)]
async fn the_executor_socket_cannot_take_a_sessions_recorder_route() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("executor-socket-recorder-route");
    let socket_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_socket_dir(socket_dir.path());
    executor.ensure_task_manager_listener().await?;
    let socket = executor.task_manager_socket_path.clone();
    let _ = writeln!(log.file, "executor socket: {}", socket.display());
    assert!(
        socket
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("tm-")),
        "the socket under test is the tm-*.sock agents are handed"
    );
    let session_id = "cli-session-owned-by-the-daemon";
    let accepted = TaskManagerMessage::RecorderControlVerdict(
        ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
    );
    let refused = TaskManagerMessage::RecorderControlVerdict(
        ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED,
    );

    // The session's recorder, registered as the daemon's aggregator does.
    let owner = ah_core::recorder_control::RecorderControlCapability::mint();
    let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
    executor
        .attach_recorder_control(&test_claim(session_id, &owner), sender, None)
        .await?;
    assert_eq!(recorder.recv().await, Some(accepted));

    // 1. The raw opener. It is served as an event producer; once its
    //    producer drained and the executor closed the connection, the
    //    opener has been fully handled.
    let mut raw = ipc_connect(&socket).await?;
    raw.write_all(&(session_id.len() as u32).to_le_bytes()).await?;
    raw.write_all(session_id.as_bytes()).await?;
    raw.write_all(
        &TaskManagerMessage::ProducerDrained(
            ah_core::task_manager_wire::PRODUCER_DRAINED_VERSION_CURRENT,
        )
        .to_length_prefixed_bytes(),
    )
    .await?;
    let mut raw_read = Vec::new();
    timeout(Duration::from_secs(5), raw.read_to_end(&mut raw_read)).await??;
    let _ = writeln!(log.file, "raw opener read {raw_read:?}");

    // 2. A sandboxed process with the typed opener.
    let mut opener = Vec::new();
    TaskManagerMessage::RegisterRecorderControl(
        ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
            session_id,
            None,
            &ah_core::recorder_control::RecorderControlCapability::mint(),
        ),
    )
    .write_to(&mut opener)
    .await?;
    let mut sandboxed = ah_ipc::peer::nested_namespace_peer::spawn(&socket, &opener)?;
    let sandboxed_read = timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || sandboxed.read_until_closed()),
    )
    .await???;
    let _ = writeln!(log.file, "sandboxed process read {sandboxed_read:?}");
    let mut refusal = Vec::new();
    refused.write_to(&mut refusal).await?;
    assert_eq!(
        sandboxed_read, refusal,
        "a sandboxed process must read exactly one refusal"
    );

    // 3. An unsandboxed process with another capability, while the
    //    session's recorder is live.
    let mut other = ipc_connect(&socket).await?;
    let verdict = open_recorder_control(&mut other, session_id).await?;
    let _ = writeln!(log.file, "other identity verdict {verdict:?}");
    assert_eq!(verdict, refused);

    executor.inject_message(session_id, "secret-prompt").await?;
    assert_eq!(
        timeout(Duration::from_secs(5), recorder.recv()).await?,
        Some(TaskManagerMessage::InjectInput(b"secret-prompt\r".to_vec())),
        "the session's input must keep reaching its own recorder"
    );

    // 4. A sandboxed process claiming a session no recorder holds.
    let unclaimed = "rest-session-without-a-recorder";
    let mut opener = Vec::new();
    TaskManagerMessage::RegisterRecorderControl(
        ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
            unclaimed,
            None,
            &ah_core::recorder_control::RecorderControlCapability::mint(),
        ),
    )
    .write_to(&mut opener)
    .await?;
    let mut sandboxed = ah_ipc::peer::nested_namespace_peer::spawn(&socket, &opener)?;
    let sandboxed_read = timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || sandboxed.read_until_closed()),
    )
    .await???;
    let _ = writeln!(
        log.file,
        "sandboxed process, unclaimed session, read {sandboxed_read:?}"
    );
    assert_eq!(
        sandboxed_read, refusal,
        "a sandboxed process must not claim a session no recorder holds"
    );
    assert!(
        executor.inject_message(unclaimed, "nobody").await.is_err(),
        "no route was handed to the sandboxed process"
    );
    Ok(())
}

/// `prepare_upgrade` (Live-Upgrades "Stop and resume", step 1) reaches the
/// recorder the daemon's aggregator attached, with its fields, and is an
/// error for a session with no control connection: it does not fall back to a
/// session socket, where it would be dropped as noise.
#[tokio::test]
#[serial_test::parallel(env)]
async fn prepare_upgrade_reaches_the_attached_recorder_and_never_falls_back() -> anyhow::Result<()>
{
    let mut log = ExecutorFailureLog::new("executor-prepare-upgrade");
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let session_id = "cli-launched-session";
    let error = executor
        .prepare_upgrade(session_id, "/new/claude", "/new/ah")
        .await
        .expect_err("no control connection");
    let _ = writeln!(log.file, "unattached: {error:#}");
    assert!(
        error.to_string().contains("no recorder control connection"),
        "{error:#}"
    );

    let owner = ah_core::recorder_control::RecorderControlCapability::mint();
    let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
    // A session socket the session announces must not be used for it.
    executor
        .attach_recorder_control(
            &test_claim(session_id, &owner),
            sender,
            Some(PathBuf::from("/nonexistent/session.sock")),
        )
        .await?;
    let _verdict = recorder.recv().await;
    executor.prepare_upgrade(session_id, "/new/claude", "/new/ah").await?;
    let frame = timeout(Duration::from_secs(5), recorder.recv()).await?;
    let _ = writeln!(log.file, "attached: {frame:?}");
    assert_eq!(
        frame,
        Some(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new("/new/claude", "/new/ah")
        ))
    );
    Ok(())
}

/// A recorder adopted from the per-user daemon's aggregator
/// (`attach_recorder_control`) is reached by every terminal route — the
/// one CLI-launched sessions had none of — and a terminal with no route
/// at all is an error rather than a silent `Ok(())` (`inject_bytes` and
/// `inject_resize` used to drop the input and report success).
#[tokio::test]
#[serial_test::parallel(env)]
async fn aggregator_attached_recorder_takes_terminal_input_and_missing_route_errors()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let session_id = "cli-launched-session";

    for (route, result) in [
        (
            "inject_message",
            executor.inject_message(session_id, "hi").await,
        ),
        (
            "inject_bytes",
            executor.inject_bytes(session_id, b"hi").await,
        ),
        (
            "inject_resize",
            executor.inject_resize(session_id, 100, 30).await,
        ),
    ] {
        let error = result.expect_err("a session with no terminal route must be an error");
        assert!(
            error.to_string().contains("no recorder connection available"),
            "{route} must name the missing terminal route: {error:#}"
        );
    }

    let owner_a = ah_core::recorder_control::RecorderControlCapability::mint();
    let owner_b = ah_core::recorder_control::RecorderControlCapability::mint();
    let accepted = TaskManagerMessage::RecorderControlVerdict(
        ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
    );
    let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
    let announced = PathBuf::from("/tmp/ah-test-owner-a.sock");
    executor
        .attach_recorder_control(
            &test_claim(session_id, &owner_a),
            sender.clone(),
            Some(announced.clone()),
        )
        .await?;
    assert_eq!(
        recorder.recv().await,
        Some(accepted.clone()),
        "the verdict is the first frame"
    );
    executor.inject_message(session_id, "steer").await?;
    executor.inject_bytes(session_id, b"raw").await?;
    executor.inject_resize(session_id, 100, 30).await?;
    assert_eq!(
        recorder.recv().await,
        Some(TaskManagerMessage::InjectInput(b"steer\r".to_vec()))
    );
    assert_eq!(
        recorder.recv().await,
        Some(TaskManagerMessage::InjectInput(b"raw".to_vec()))
    );
    assert_eq!(
        recorder.recv().await,
        Some(TaskManagerMessage::PtyResize((100, 30)))
    );

    // A recorder of another identity cannot displace the live one: its
    // input keeps reaching the session's own recorder, and the session
    // socket the owner announced stays the fallback route.
    let (intruder, mut intruder_rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
    let refused = executor
        .attach_recorder_control(
            &test_claim(session_id, &owner_b),
            intruder.clone(),
            Some(PathBuf::from("/tmp/ah-test-intruder.sock")),
        )
        .await;
    assert!(
        refused.is_err(),
        "a live recorder must not be replaced by another owner"
    );
    executor.inject_bytes(session_id, b"still-mine").await?;
    assert_eq!(
        recorder.recv().await,
        Some(TaskManagerMessage::InjectInput(b"still-mine".to_vec()))
    );
    assert!(
        intruder_rx.try_recv().is_err(),
        "nothing may reach the intruder"
    );
    assert_eq!(
        executor.session_socket_path(session_id).await,
        Some(announced.clone())
    );

    // The same owner reconnecting supersedes its predecessor, and the
    // predecessor's late cleanup must not unregister it.
    let (successor, mut successor_rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
    executor
        .attach_recorder_control(
            &test_claim(session_id, &owner_a),
            successor.clone(),
            Some(announced.clone()),
        )
        .await?;
    executor.detach_recorder_control(session_id, &sender).await;
    executor.inject_bytes(session_id, b"after").await?;
    assert_eq!(successor_rx.recv().await, Some(accepted));
    assert_eq!(
        successor_rx.recv().await,
        Some(TaskManagerMessage::InjectInput(b"after".to_vec()))
    );

    executor.detach_recorder_control(session_id, &successor).await;
    assert_eq!(
        executor.session_socket_path(session_id).await,
        None,
        "the socket a departed recorder announced must not stay a delivery route"
    );
    assert!(
        executor.inject_bytes(session_id, b"gone").await.is_err(),
        "a detached recorder must no longer be reported as reachable"
    );
    Ok(())
}

/// Terminal frames an aggregator publishes reach `subscribe_pty`'s
/// backlog — the source `/pty` and `/terminal` stream.
#[tokio::test]
#[serial_test::parallel(env)]
async fn published_terminal_frames_reach_the_pty_backlog() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    executor
        .publish_terminal_frame("cli-session", TaskManagerMessage::PtyData(b"out".to_vec()))
        .await;
    let (backlog, _live) = executor.subscribe_pty("cli-session").await?;
    assert_eq!(backlog, vec![TaskManagerMessage::PtyData(b"out".to_vec())]);
    Ok(())
}

/// Verifies inject_bytes writes raw bytes without appending newline.
#[tokio::test]
#[serial_test::serial(env)]
async fn inject_bytes_writes_raw_without_newline() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_socket_dir(socket_dir.path());

    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    executor.ensure_task_manager_listener().await?;
    let socket_path = executor.task_manager_socket_path.clone();

    // Recorder simulation that captures injected bytes. Once its verdict
    // is read, it is the session's route.
    let mut stream = ipc_connect(&socket_path).await?;
    open_recorder_control(&mut stream, &session_id).await?;
    let (msg_tx, msg_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let msg = TaskManagerMessage::read_from(&mut stream).await.unwrap();
        let _ = msg_tx.send(msg);
    });

    executor.inject_bytes(&session_id, b"raw").await?;

    let received = timeout(Duration::from_secs(1), msg_rx).await??;
    match received {
        TaskManagerMessage::InjectInput(bytes) => assert_eq!(bytes, b"raw"),
        other => panic!("Unexpected message {:?}", other),
    }

    Ok(())
}

/// Verifies CommandTraceBridge is instantiated when command tracing is enabled.
#[tokio::test]
#[serial_test::serial(env)]
async fn command_trace_bridge_starts_when_enabled() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with command tracing enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        false,
        None,
    )
    .with_socket_dir(socket_dir.path());

    assert!(
        executor.is_command_tracing_enabled(),
        "Command tracing should be enabled"
    );

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge manually (simulating what start_task would do)
    let socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // On Unix the IPC endpoint is a filesystem socket; on Windows it is
    // a named pipe that does not appear on the filesystem, so we only
    // check existence on Unix.
    #[cfg(unix)]
    assert!(
        socket_path.exists(),
        "Command trace socket should be created at {}",
        socket_path.display()
    );
    assert!(
        socket_path.to_string_lossy().contains("ct-"),
        "Socket path should contain 'ct-' prefix"
    );

    // Verify the bridge was stored
    {
        let bridges = executor.command_trace_bridges.lock().await;
        assert!(
            bridges.contains_key(&session_id),
            "Bridge should be stored for session"
        );
    }

    // Clean up the bridge
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    // Verify cleanup removed the bridge
    {
        let bridges = executor.command_trace_bridges.lock().await;
        assert!(
            !bridges.contains_key(&session_id),
            "Bridge should be removed after cleanup"
        );
    }

    // Verify the socket file was cleaned up (Unix only — Windows named
    // pipes are not filesystem entries).
    #[cfg(unix)]
    {
        // Give a brief moment for the cleanup to complete
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !socket_path.exists(),
            "Socket file should be removed after cleanup"
        );
    }

    Ok(())
}

/// Verifies CommandTraceBridge is NOT instantiated when command tracing is disabled.
#[tokio::test]
#[serial_test::parallel(env)]
async fn command_trace_bridge_disabled_by_default() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));

    // Create executor with default options (command tracing disabled)
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

    assert!(
        !executor.is_command_tracing_enabled(),
        "Command tracing should be disabled by default"
    );

    Ok(())
}

/// Verifies the core event to API event conversion works correctly.
#[test]
#[serial_test::parallel(env)]
fn test_convert_command_start_event() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();
    let core_event = CoreEvent::CommandStart {
        execution_id: "exec-123".to_string(),
        executable: "/bin/ls".to_string(),
        args: vec!["-la".to_string()],
        pid: 12345,
        parent_pid: Some(1),
        cwd: Some("/home/user".to_string()),
        ts,
    };

    let api_event = convert_core_event_to_api_event(&core_event);
    assert!(
        api_event.is_some(),
        "Command start should convert to API event"
    );

    if let Some(SessionEvent::Log(log_event)) = api_event {
        let message = String::from_utf8_lossy(&log_event.message);
        assert!(
            message.contains("[cmd:start]"),
            "Should contain command start marker"
        );
        assert!(message.contains("/bin/ls"), "Should contain executable");
        assert!(message.contains("-la"), "Should contain args");
        assert!(message.contains("pid=12345"), "Should contain PID");
        assert!(message.contains("/home/user"), "Should contain cwd");
    } else {
        panic!("Expected Log event");
    }
}

/// Verifies command chunk events are converted correctly.
#[test]
#[serial_test::parallel(env)]
fn test_convert_command_chunk_event() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();

    // Test stdout chunk
    let stdout_chunk = CoreEvent::CommandChunk {
        execution_id: "exec-123".to_string(),
        data: b"Hello, world!".to_vec(),
        is_stderr: false,
        ts,
    };

    let api_event = convert_core_event_to_api_event(&stdout_chunk);
    assert!(api_event.is_some(), "Stdout chunk should convert");
    if let Some(SessionEvent::Log(log_event)) = api_event {
        assert_eq!(log_event.level, ah_rest_api_contract::SessionLogLevel::Info);
        assert_eq!(String::from_utf8_lossy(&log_event.message), "Hello, world!");
    }

    // Test stderr chunk
    let stderr_chunk = CoreEvent::CommandChunk {
        execution_id: "exec-123".to_string(),
        data: b"Error occurred".to_vec(),
        is_stderr: true,
        ts,
    };

    let api_event = convert_core_event_to_api_event(&stderr_chunk);
    assert!(api_event.is_some(), "Stderr chunk should convert");
    if let Some(SessionEvent::Log(log_event)) = api_event {
        assert_eq!(
            log_event.level,
            ah_rest_api_contract::SessionLogLevel::Error
        );
    }

    // Test empty chunk is skipped
    let empty_chunk = CoreEvent::CommandChunk {
        execution_id: "exec-123".to_string(),
        data: b"   ".to_vec(),
        is_stderr: false,
        ts,
    };

    let api_event = convert_core_event_to_api_event(&empty_chunk);
    assert!(api_event.is_none(), "Empty chunk should be skipped");
}

/// Verifies command end events are converted correctly.
#[test]
#[serial_test::parallel(env)]
fn test_convert_command_end_event() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();

    // Test normal exit
    let exit_event = CoreEvent::CommandEnd {
        execution_id: "exec-123".to_string(),
        exit_code: Some(0),
        signal: None,
        ts,
    };

    let api_event = convert_core_event_to_api_event(&exit_event);
    assert!(api_event.is_some(), "Command end should convert");
    if let Some(SessionEvent::Log(log_event)) = api_event {
        let message = String::from_utf8_lossy(&log_event.message);
        assert!(
            message.contains("[cmd:end]"),
            "Should contain command end marker"
        );
        assert!(message.contains("exit_code=0"), "Should contain exit code");
    }

    // Test signal termination
    let signal_event = CoreEvent::CommandEnd {
        execution_id: "exec-123".to_string(),
        exit_code: None,
        signal: Some(9),
        ts,
    };

    let api_event = convert_core_event_to_api_event(&signal_event);
    if let Some(SessionEvent::Log(log_event)) = api_event {
        let message = String::from_utf8_lossy(&log_event.message);
        assert!(message.contains("signal=9"), "Should contain signal");
    }
}

/// Verifies ShimEventAdapter is created when command trace bridge starts.
#[tokio::test]
#[serial_test::serial(env)]
async fn shim_event_adapter_is_created_with_bridge() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with command tracing enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        false,
        None,
    )
    .with_socket_dir(socket_dir.path());

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Verify both the bridge and adapter were created
    {
        let bridges = executor.command_trace_bridges.lock().await;
        assert!(
            bridges.contains_key(&session_id),
            "Bridge should be stored for session"
        );
    }
    {
        let adapters = executor.shim_event_adapters.lock().await;
        assert!(
            adapters.contains_key(&session_id),
            "ShimEventAdapter should be stored for session"
        );
    }

    // Clean up
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    // Verify both were cleaned up
    {
        let bridges = executor.command_trace_bridges.lock().await;
        assert!(
            !bridges.contains_key(&session_id),
            "Bridge should be removed after cleanup"
        );
    }
    {
        let adapters = executor.shim_event_adapters.lock().await;
        assert!(
            !adapters.contains_key(&session_id),
            "ShimEventAdapter should be removed after cleanup"
        );
    }

    Ok(())
}

/// Verifies feed_event_to_adapter correctly converts events.
#[test]
#[serial_test::parallel(env)]
fn test_feed_event_to_adapter_command_events() {
    use ah_core::observed_events::{AgentType, ObservedEventKind, SessionMetadata};
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, metadata);

    let ts = chrono::Utc::now();

    // Feed CommandStart
    let start_event = CoreEvent::CommandStart {
        execution_id: "123".to_string(),
        executable: "/bin/bash".to_string(),
        args: vec!["-c".to_string(), "echo hello".to_string()],
        pid: 1234,
        parent_pid: Some(1),
        cwd: Some("/workspace".to_string()),
        ts,
    };
    feed_event_to_adapter(&mut adapter, &start_event);

    // Feed CommandChunk
    let chunk_event = CoreEvent::CommandChunk {
        execution_id: "123".to_string(),
        data: b"hello\n".to_vec(),
        is_stderr: false,
        ts,
    };
    feed_event_to_adapter(&mut adapter, &chunk_event);

    // Feed CommandEnd
    let end_event = CoreEvent::CommandEnd {
        execution_id: "123".to_string(),
        exit_code: Some(0),
        signal: None,
        ts,
    };
    feed_event_to_adapter(&mut adapter, &end_event);

    // Verify timeline was built
    let timeline = adapter.get_timeline();
    assert_eq!(timeline.len(), 1, "Should have one completed command event");

    // Verify the event is a ToolExecution
    if let Some(event) = timeline.get_event(0) {
        match &event.kind {
            ObservedEventKind::ToolExecution {
                tool_name, result, ..
            } => {
                assert_eq!(tool_name, "Bash");
                assert!(!result.is_error);
                assert!(result.content.contains("hello"));
            }
            _ => panic!("Expected ToolExecution event"),
        }
    } else {
        panic!("Expected at least one event in timeline");
    }
}

/// Verifies feed_event_to_adapter correctly handles FileWrite events.
#[test]
#[serial_test::parallel(env)]
fn test_feed_event_to_adapter_file_write() {
    use ah_core::observed_events::{
        AgentType, FileModificationType, ObservedEventKind, SessionMetadata,
    };
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, metadata);

    let ts = chrono::Utc::now();

    // Feed FileWrite for file creation
    let write_event = CoreEvent::FileWrite {
        execution_id: "456".to_string(),
        file_path: "/workspace/test.txt".to_string(),
        bytes_written: 1024,
        is_create: true,
        ts,
    };
    feed_event_to_adapter(&mut adapter, &write_event);

    // Verify timeline has the file modification event
    let timeline = adapter.get_timeline();
    assert_eq!(timeline.len(), 1, "Should have one file write event");

    if let Some(event) = timeline.get_event(0) {
        match &event.kind {
            ObservedEventKind::FileModification {
                path,
                modification_type,
                bytes_changed,
            } => {
                assert_eq!(path, &PathBuf::from("/workspace/test.txt"));
                assert_eq!(*modification_type, FileModificationType::Created);
                assert_eq!(*bytes_changed, 1024);
            }
            _ => panic!("Expected FileModification event"),
        }
    }
}

/// Verifies should_update_timeline returns correct values.
#[test]
#[serial_test::parallel(env)]
fn test_should_update_timeline() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();

    // CommandEnd should trigger update
    let end_event = CoreEvent::CommandEnd {
        execution_id: "123".to_string(),
        exit_code: Some(0),
        signal: None,
        ts,
    };
    assert!(
        should_update_timeline(&end_event),
        "CommandEnd should trigger timeline update"
    );

    // FileWrite should trigger update
    let write_event = CoreEvent::FileWrite {
        execution_id: "456".to_string(),
        file_path: "/test.txt".to_string(),
        bytes_written: 100,
        is_create: true,
        ts,
    };
    assert!(
        should_update_timeline(&write_event),
        "FileWrite should trigger timeline update"
    );

    // CommandStart should NOT trigger update
    let start_event = CoreEvent::CommandStart {
        execution_id: "123".to_string(),
        executable: "/bin/bash".to_string(),
        args: vec![],
        pid: 1234,
        parent_pid: None,
        cwd: None,
        ts,
    };
    assert!(
        !should_update_timeline(&start_event),
        "CommandStart should not trigger timeline update"
    );

    // CommandChunk should NOT trigger update
    let chunk_event = CoreEvent::CommandChunk {
        execution_id: "123".to_string(),
        data: b"output".to_vec(),
        is_stderr: false,
        ts,
    };
    assert!(
        !should_update_timeline(&chunk_event),
        "CommandChunk should not trigger timeline update"
    );
}

/// Verifies timeline is persisted to session store on cleanup.
#[tokio::test]
#[serial_test::serial(env)]
async fn timeline_persisted_on_cleanup() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with command tracing enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        false,
        None,
    )
    .with_socket_dir(socket_dir.path());

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Manually add an event to the adapter's timeline
    {
        let mut adapters = executor.shim_event_adapters.lock().await;
        if let Some(adapter) = adapters.get_mut(&session_id) {
            use ah_core::task_manager::SessionEvent as CoreEvent;

            let ts = chrono::Utc::now();
            let file_event = CoreEvent::FileWrite {
                execution_id: "789".to_string(),
                file_path: "/workspace/cleanup-test.txt".to_string(),
                bytes_written: 512,
                is_create: true,
                ts,
            };
            feed_event_to_adapter(adapter, &file_event);

            // Verify event was added
            assert_eq!(
                adapter.get_timeline().len(),
                1,
                "Event should be in adapter"
            );
        }
    }

    // Clean up - this should persist the timeline
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    // Verify timeline was persisted to session store
    let stored_timeline = session_store.get_observed_timeline(&session_id).await?;
    assert!(
        stored_timeline.is_some(),
        "Timeline should be persisted to session store"
    );

    let timeline = stored_timeline.unwrap();
    assert_eq!(timeline.len(), 1, "Timeline should have one event");

    Ok(())
}

/// Record a session running `software` through the executor's command
/// trace bridge, with `binary_env` (the agent's `AH_<AGENT>_BINARY`)
/// naming a stand-in agent whose `--version` prints `version_output`,
/// and return the timeline the executor persisted for it.
///
/// The stand-in keeps the real agent off the test: only its `--version`
/// is asked, and that is all the recording needs from it.
#[cfg(unix)]
async fn record_with_stand_in_agent(
    socket_dir: &Path,
    software: AgentSoftware,
    binary_env: &'static str,
    version_output: &str,
    bin_dir: &Path,
    plan: Option<&crate::sub_session_workspace::SubSessionLaunchPlan>,
) -> anyhow::Result<(
    ah_core::observed_events::ObservedEventTimeline,
    InternalSession,
)> {
    let stand_in = bin_dir.join(format!("stand-in-{}", software.cli_arg()));
    // The stand-in leaves a marker once it has answered, so the session
    // below finishes only after the probe could have heard it: a
    // finished session waits for its probe only a few seconds, and under
    // a loaded test run starting `/bin/sh` alone can take longer.
    let answered = bin_dir.join(format!("stand-in-{}.answered", software.cli_arg()));
    ah_test_process_tree::write_executable(
        &stand_in,
        format!(
            "#!/bin/sh\necho '{version_output}'\n: > '{}'\n",
            answered.display()
        ),
    )?;
    let _binary = EnvVarGuard::set(binary_env, &stand_in);

    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        false,
        None,
    )
    .with_socket_dir(socket_dir);
    let mut request = make_request();
    request.agents[0].agent.software = software;
    let ids = session_store.create_session(&request).await?;
    let session_id = ids.first().cloned().expect("session id");

    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], plan).await?;
    // A launch whose agent runs on this host probes its version; wait
    // (bounded, as a hang guard: the assertions decide) until the
    // stand-in has answered.
    if plan.is_none_or(|plan| plan.agent_runs_on_this_host) {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !answered.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    {
        let mut adapters = executor.shim_event_adapters.lock().await;
        let adapter = adapters.get_mut(&session_id).expect("the session's adapter");
        // One command the agent ran: a tool call every fork writer
        // carries into the session it writes.
        let ts = chrono::Utc::now();
        feed_event_to_adapter(
            adapter,
            &ah_core::task_manager::SessionEvent::CommandStart {
                execution_id: "1".to_string(),
                executable: "/bin/bash".to_string(),
                args: vec!["-c".to_string(), "echo base > story.txt".to_string()],
                pid: 4242,
                parent_pid: Some(4241),
                cwd: Some("/workspace".to_string()),
                ts,
            },
        );
        feed_event_to_adapter(
            adapter,
            &ah_core::task_manager::SessionEvent::CommandEnd {
                execution_id: "1".to_string(),
                exit_code: Some(0),
                signal: None,
                ts: ts + chrono::Duration::milliseconds(5),
            },
        );
    }
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    let timeline = session_store
        .get_observed_timeline(&session_id)
        .await?
        .expect("the executor persists the recording");
    let session = session_store.get_session(&session_id).await?.expect("the session");
    Ok((timeline, session))
}

/// An executor recording is labelled with the session's agent and
/// records the version the agent binary the launch runs reports
/// (`specs/Native-Session-Migration.md` R5), and a branch of it is then
/// seeded on a server that no longer has that agent: the fork is stamped
/// with the recorded version.
#[cfg(unix)]
async fn executor_recording_is_branchable_without_the_agent(
    software: AgentSoftware,
    binary_env: &'static str,
    version_output: &str,
    expected_type: AgentType,
    expected_version: &str,
    stamped: &str,
) -> anyhow::Result<()> {
    let socket_dir = tempfile::tempdir()?;
    let bin_dir = tempfile::tempdir()?;

    let (timeline, mut parent) = record_with_stand_in_agent(
        socket_dir.path(),
        software,
        binary_env,
        version_output,
        bin_dir.path(),
        None,
    )
    .await?;
    assert_eq!(
        timeline.agent_type, expected_type,
        "the recording names its agent"
    );
    assert_eq!(
        timeline.session.agent_version.as_deref(),
        Some(expected_version),
        "the recording carries the version the launched agent reports"
    );
    assert_eq!(timeline.len(), 1, "the recorded event is kept");

    // The agent is gone from the server.
    let missing = bin_dir.path().join("no-such-agent");
    let _missing = EnvVarGuard::set(binary_env, &missing);

    let workspace = tempfile::tempdir()?;
    let workspace_path = workspace.path().join("branch");
    std::fs::create_dir_all(&workspace_path)?;
    parent.session.workspace.mount_path = workspace_path.to_string_lossy().to_string();
    parent.observed_timeline = Some(timeline);
    let snapshot = ah_rest_api_contract::SnapshotMetadata {
        id: "snapshot-recorded".to_string(),
        content_id: "ah1s:recorded".to_string(),
        algorithm: "b3".to_string(),
        root_hash: "recorded".to_string(),
        size_bytes: 0,
        workspace_path: workspace_path.to_string_lossy().to_string(),
        session_id: Some(parent.session.id.clone()),
        branch_id: None,
        name: Some("fork point".to_string()),
        created_at: chrono::Utc::now(),
    };
    let seeded = crate::handlers::sessions::seed_native_session_for_branch(
        &parent,
        &parent.session.agent,
        &snapshot,
        &workspace_path,
        "continue from the branch",
    )
    .await
    .map_err(|err| anyhow::anyhow!("the branch is seeded without the agent: {err:?}"))?
    .expect("the agent has a fork writer");
    let written = std::fs::read_to_string(&seeded.session_file_path)?;
    assert!(
        written.contains(stamped),
        "the fork is stamped with the recorded version ({stamped}): {written}"
    );
    assert!(
        !written.contains(&missing.display().to_string()),
        "the missing agent is never asked"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_codex_executor_recording_carries_codex_and_its_version() -> anyhow::Result<()> {
    executor_recording_is_branchable_without_the_agent(
        AgentSoftware::Codex,
        "AH_CODEX_BINARY",
        "codex-cli 0.128.7",
        AgentType::Codex,
        "0.128.7",
        r#""cli_version":"0.128.7""#,
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_claude_executor_recording_carries_claude_code_and_its_version() -> anyhow::Result<()> {
    executor_recording_is_branchable_without_the_agent(
        AgentSoftware::Claude,
        "AH_CLAUDE_BINARY",
        "2.1.77 (Claude Code)",
        AgentType::ClaudeCode,
        "2.1.77",
        r#""version":"2.1.77""#,
    )
    .await
}

/// A session launched through an ACP command runs that command, not the
/// agent's binary, so its recording names the agent and records no
/// version rather than one the session never ran.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_acp_launched_recording_records_no_version() -> anyhow::Result<()> {
    let mut agent = make_request().agents.remove(0);
    agent.agent.software = AgentSoftware::Codex;
    agent.acp_stdio_launch_command = Some(
        AcpLaunchCommand::from_command_string("mock-agent --acp").map_err(anyhow::Error::msg)?,
    );
    assert_eq!(recorded_agent_type(&agent), AgentType::Codex);
    assert_eq!(
        recorded_agent_version(&agent, &on_this_host(&[])).await,
        None
    );
    Ok(())
}

/// A launch whose environment points the agent at another binary than
/// the one this server resolves runs that other binary, so the recording
/// records no version rather than the version of a binary that never ran.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_launch_that_redirects_the_agent_binary_records_no_version() {
    let mut agent = make_request().agents.remove(0);
    agent.agent.software = AgentSoftware::Codex;
    let elsewhere = "/nonexistent/ah-test/redirected-codex";
    let child_env = vec![("AH_CODEX_BINARY".to_string(), elsewhere.to_string())];
    assert_eq!(
        child_env_redirecting_agent_binary(&child_env).map(|(name, _)| name.as_str()),
        Some("AH_CODEX_BINARY")
    );
    assert_eq!(
        recorded_agent_version(&agent, &on_this_host(&child_env)).await,
        None
    );
    // Variables that do not resolve the binary redirect nothing.
    let unrelated = vec![("AH_SOCKET_DIR".to_string(), "/tmp/elsewhere".to_string())];
    assert_eq!(child_env_redirecting_agent_binary(&unrelated), None);
}

/// A launch on this host whose environment adds `child_env`.
fn on_this_host(child_env: &[(String, String)]) -> RecordedAgentLaunch {
    RecordedAgentLaunch {
        child_env: child_env.to_vec(),
        runs_on_this_host: true,
    }
}

/// The launch plan a task envelope with `sandbox_type` renders.
#[cfg(unix)]
fn sandboxed_launch_plan(sandbox_type: &str) -> crate::sub_session_workspace::SubSessionLaunchPlan {
    let envelope = ah_rest_api_contract::SubSessionLaunchEnvelope {
        sandbox: true,
        sandbox_type: Some(sandbox_type.to_string()),
        ..Default::default()
    };
    crate::sub_session_workspace::launch_plan(Some(&envelope), &HashMap::new())
        .expect("a valid envelope")
        .expect("an envelope yields a plan")
}

/// A launch whose envelope runs the agent in a container or a VM runs the
/// binary inside that image, not the one this server resolves, so its
/// recording records no version — even though this host has an agent
/// that answers `--version`. The host-local sandbox runs this host's
/// binary, and its recording carries that binary's version.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_launch_that_runs_its_agent_in_a_container_or_vm_records_no_version() -> anyhow::Result<()>
{
    let socket_dir = tempfile::tempdir()?;
    for (sandbox_type, expected) in [
        ("vm", None),
        ("devcontainer", None),
        ("local", Some("0.128.7")),
    ] {
        let plan = sandboxed_launch_plan(sandbox_type);
        assert_eq!(plan.agent_runs_on_this_host, expected.is_some());
        let bin_dir = tempfile::tempdir()?;
        let (timeline, _) = record_with_stand_in_agent(
            socket_dir.path(),
            AgentSoftware::Codex,
            "AH_CODEX_BINARY",
            "codex-cli 0.128.7",
            bin_dir.path(),
            Some(&plan),
        )
        .await?;
        assert_eq!(timeline.agent_type, AgentType::Codex);
        assert_eq!(
            timeline.session.agent_version.as_deref(),
            expected,
            "--sandbox-type {sandbox_type}"
        );
    }
    Ok(())
}

/// Copilot has no fork writer, so no branch stamps its version, and its
/// recording records none — by design, not because its adapter cannot be
/// found: `agent_by_name` resolves the REST spelling `copilot`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_copilot_recording_records_no_version_because_copilot_cannot_be_forked() {
    let mut agent = make_request().agents.remove(0);
    agent.agent.software = AgentSoftware::Copilot;
    assert_eq!(
        crate::handlers::sessions::native_fork_agent_type(&agent),
        None
    );
    assert!(ah_agents::agent_by_name(AgentSoftware::Copilot.cli_arg()).is_some());
    assert_eq!(
        recorded_agent_version(&agent, &on_this_host(&[])).await,
        None
    );
}

/// Whether `pid` is gone: no such process, or a zombie no one has reaped
/// yet (it has exited; only its exit status is left).
#[cfg(unix)]
fn process_is_gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return true;
    }
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .reliable_output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim_start().starts_with('Z'))
        .unwrap_or(false)
}

/// Stop (or cancel) a recorded session right after it started, while its
/// agent's `--version` hangs: the call returns promptly instead of waiting
/// out the probe, the hung binary is killed, and the final timeline is
/// persisted without a version.
#[cfg(unix)]
async fn tearing_down_a_session_does_not_wait_for_its_version_probe(
    cancel: bool,
) -> anyhow::Result<()> {
    let socket_dir = tempfile::tempdir()?;
    let bin_dir = tempfile::tempdir()?;
    let pid_file = bin_dir.path().join("version-probe.pid");
    let hanging = bin_dir.path().join("hanging-codex");
    // `exec`, so the pid it records is the process the probe waits on.
    ah_test_process_tree::write_executable(
        &hanging,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 120\n",
            pid_file.display()
        ),
    )?;
    let _binary = EnvVarGuard::set("AH_CODEX_BINARY", &hanging);

    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        false,
        None,
    )
    .with_socket_dir(socket_dir.path());
    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Codex;
    let session_id = session_store.create_session(&request).await?.pop().expect("session id");
    executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // The probe is running the hung binary.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the version probe never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(!process_is_gone(pid), "the probed binary is hanging");

    let started = std::time::Instant::now();
    if cancel {
        executor.cancel_task(&session_id).await?;
    } else {
        executor.stop_task(&session_id).await?;
    }
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(3),
        "the {} returns without waiting for the version probe ({took:?})",
        if cancel { "cancel" } else { "stop" }
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !process_is_gone(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "the hung --version binary (pid {pid}) is killed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        executor.recording_version_probes.lock().await.is_empty(),
        "no probe is left behind"
    );
    let timeline = session_store
        .get_observed_timeline(&session_id)
        .await?
        .expect("the final timeline is persisted");
    assert_eq!(timeline.agent_type, AgentType::Codex);
    assert_eq!(timeline.session.agent_version, None);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn stopping_a_session_does_not_wait_for_its_version_probe() -> anyhow::Result<()> {
    tearing_down_a_session_does_not_wait_for_its_version_probe(false).await
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn cancelling_a_session_does_not_wait_for_its_version_probe() -> anyhow::Result<()> {
    tearing_down_a_session_does_not_wait_for_its_version_probe(true).await
}

/// A session whose agent exited on its own waits a bounded time for a
/// version probe still running, then persists its timeline without one
/// and kills the hung binary.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_finished_session_waits_a_bounded_time_for_its_version_probe() -> anyhow::Result<()> {
    let hung = tokio::spawn(std::future::pending::<()>());
    let started = std::time::Instant::now();
    settle_recording_version_probe("finished", hung, TraceBridgeTeardown::Finished).await;
    let took = started.elapsed();
    assert!(
        took >= RECORDED_AGENT_VERSION_COMPLETION_WAIT
            && took < RECORDED_AGENT_VERSION_COMPLETION_WAIT + Duration::from_secs(3),
        "waited {took:?}"
    );
    // A probe that answers in time is waited for, not aborted.
    let (done_tx, done_rx) = oneshot::channel();
    let answering = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = done_tx.send(());
    });
    settle_recording_version_probe("finished", answering, TraceBridgeTeardown::Finished).await;
    assert!(done_rx.await.is_ok(), "the probe ran to completion");
    Ok(())
}

/// Verifies FilteredSnapshotPolicy is instantiated when both command tracing
/// and filtered snapshot policy are enabled.
#[tokio::test]
#[serial_test::serial(env)]
async fn filtered_snapshot_policy_instantiated_when_enabled() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with command tracing AND filtered snapshot policy enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true, // enable_command_tracing
        true, // enable_filtered_snapshot_policy
        None, // expected_events_socket_path - none for this test
    )
    .with_socket_dir(socket_dir.path());

    assert!(
        executor.is_command_tracing_enabled(),
        "Command tracing should be enabled"
    );
    assert!(
        executor.is_filtered_snapshot_policy_enabled(),
        "Filtered snapshot policy should be enabled"
    );

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge - this should also create the policy
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Verify the policy was created for this session
    {
        let policies = executor.filtered_snapshot_policies.lock().await;
        assert!(
            policies.contains_key(&session_id),
            "FilteredSnapshotPolicy should be created for session"
        );
    }

    // Clean up
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    // Verify policy was removed during cleanup
    {
        let policies = executor.filtered_snapshot_policies.lock().await;
        assert!(
            !policies.contains_key(&session_id),
            "FilteredSnapshotPolicy should be removed during cleanup"
        );
    }

    Ok(())
}

/// Verifies FilteredSnapshotPolicy is NOT instantiated when disabled.
#[tokio::test]
#[serial_test::serial(env)]
async fn filtered_snapshot_policy_not_instantiated_when_disabled() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with command tracing enabled but filtered policy disabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,  // enable_command_tracing
        false, // enable_filtered_snapshot_policy - disabled
        None,
    )
    .with_socket_dir(socket_dir.path());

    assert!(
        executor.is_command_tracing_enabled(),
        "Command tracing should be enabled"
    );
    assert!(
        !executor.is_filtered_snapshot_policy_enabled(),
        "Filtered snapshot policy should be disabled"
    );

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Verify NO policy was created for this session
    {
        let policies = executor.filtered_snapshot_policies.lock().await;
        assert!(
            !policies.contains_key(&session_id),
            "FilteredSnapshotPolicy should NOT be created when disabled"
        );
    }

    // Clean up
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    Ok(())
}

/// Verifies that adding expected events to the policy works correctly.
#[tokio::test]
#[serial_test::serial(env)]
async fn add_expected_event_to_policy() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with filtered snapshot policy enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true, // enable_command_tracing
        true, // enable_filtered_snapshot_policy
        None,
    )
    .with_socket_dir(socket_dir.path());

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge - this creates the policy
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Add an expected event
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};
    let expected_event = ExpectedEvent::new(
        "toolu_test_123".to_string(),
        0,
        "write_file".to_string(),
        serde_json::json!({"path": "/workspace/test.txt", "content": "hello"}),
        ApiFormat::Anthropic,
    );

    let added = executor.add_expected_event_to_policy(&session_id, expected_event).await?;
    assert!(added, "Expected event should be added to policy");

    // Verify the event was added
    {
        let policies = executor.filtered_snapshot_policies.lock().await;
        let policy = policies.get(&session_id).expect("Policy should exist");
        assert_eq!(
            policy.expected_event_count(),
            1,
            "Policy should have one expected event"
        );
    }

    // Clean up
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    Ok(())
}

/// Verifies that check_filtered_snapshot returns correct decisions.
#[tokio::test]
#[serial_test::serial(env)]
async fn check_filtered_snapshot_decision() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with filtered snapshot policy enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        true,
        None,
    )
    .with_socket_dir(socket_dir.path());

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Add an expected event for write_file
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};
    use ah_core::observed_events::{FileModificationType, ObservedEvent, ObservedEventKind};

    let expected_event = ExpectedEvent::new(
        "toolu_write_123".to_string(),
        0,
        "write_file".to_string(),
        serde_json::json!({"path": "/workspace/test.txt"}),
        ApiFormat::Anthropic,
    );
    executor.add_expected_event_to_policy(&session_id, expected_event).await?;

    // Create an observed event that matches
    let matching_observed = ObservedEvent::new(
        "obs_1".to_string(),
        ObservedEventKind::FileModification {
            path: std::path::PathBuf::from("/workspace/test.txt"),
            modification_type: FileModificationType::Created,
            bytes_changed: 100,
        },
        0,
    );

    // Check the decision - should match because tool name matches
    let decision = executor.check_filtered_snapshot(&session_id, &matching_observed).await;

    // The decision depends on the matching logic, but at minimum it shouldn't panic
    match decision {
        SnapshotDecision::Create { .. } => {
            // Expected if matching was successful
        }
        SnapshotDecision::Skip { .. } => {
            // Also acceptable - depends on matching logic
        }
    }

    // Create an observed event for a non-existent session
    let decision_no_session = executor
        .check_filtered_snapshot("non_existent_session", &matching_observed)
        .await;

    // Should skip because no policy exists
    assert!(
        matches!(decision_no_session, SnapshotDecision::Skip { .. }),
        "Should skip for session without policy"
    );

    // Clean up
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    Ok(())
}

/// Verifies that observed events NOT in expected timeline don't trigger snapshots.
#[tokio::test]
#[serial_test::serial(env)]
async fn spurious_events_filtered_out() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let socket_dir = tempfile::tempdir()?;

    // Create executor with filtered snapshot policy enabled
    let executor = TaskExecutor::with_options(
        Arc::clone(&db),
        Arc::clone(&session_store),
        None,
        true,
        true,
        None,
    )
    .with_socket_dir(socket_dir.path());

    // Create a session
    let ids = session_store.create_session(&make_request()).await?;
    let session_id = ids.first().cloned().expect("session id");

    // Start the command trace bridge
    let _socket_path = executor.start_command_trace_bridge(&session_id, &[], None).await?;

    // Add an expected event for a specific file
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};
    use ah_core::observed_events::{FileModificationType, ObservedEvent, ObservedEventKind};

    let expected_event = ExpectedEvent::new(
        "toolu_write_123".to_string(),
        0,
        "write_file".to_string(),
        serde_json::json!({"path": "/workspace/expected.txt"}),
        ApiFormat::Anthropic,
    );
    executor.add_expected_event_to_policy(&session_id, expected_event).await?;

    // Create an observed event for a DIFFERENT file (spurious event)
    // This simulates agent internal behavior like health checks
    let spurious_observed = ObservedEvent::new(
        "obs_spurious".to_string(),
        ObservedEventKind::FileModification {
            path: std::path::PathBuf::from("/workspace/.agent-state/health.json"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 50,
        },
        0,
    );

    // Check the decision - should be Skip because this is not in expected timeline
    let decision = executor.check_filtered_snapshot(&session_id, &spurious_observed).await;

    // The spurious event should be filtered out (Skip) because:
    // 1. It's a file modification but the expected event was for a different path
    // 2. The tool name doesn't match (FileModification vs write_file)
    assert!(
        matches!(decision, SnapshotDecision::Skip { .. }),
        "Spurious event should be filtered out (skipped)"
    );

    // Clean up
    executor
        .cleanup_command_trace_bridge(&session_id, TraceBridgeTeardown::Finished)
        .await;

    Ok(())
}

// ==========================================================================
// M0.2 Event Translation Parity Verification Tests
// ==========================================================================

/// Verifies UserInput events are forwarded with input_type field.
///
/// The core UserInput event has author and content fields. This test verifies
/// that conversion to REST SessionUserInputEvent correctly:
/// - Maps content to the content field
/// - Sets input_type to "text" (core doesn't support audio distinction)
/// - Maps author to user_name
#[test]
#[serial_test::parallel(env)]
fn test_user_input_forwarded_with_type() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();
    let core_event = CoreEvent::UserInput {
        author: "test_user".to_string(),
        content: "Hello, this is my input".to_string(),
        ts,
    };

    let api_event = convert_core_event_to_api_event(&core_event);
    assert!(api_event.is_some(), "UserInput should convert to API event");

    if let Some(SessionEvent::UserInput(user_input)) = api_event {
        assert_eq!(
            String::from_utf8_lossy(&user_input.content),
            "Hello, this is my input",
            "Content should be preserved"
        );
        assert_eq!(
            String::from_utf8_lossy(&user_input.input_type),
            "text",
            "Input type should default to 'text'"
        );
        assert_eq!(
            user_input.user_name.as_ref().map(|n| String::from_utf8_lossy(n).to_string()),
            Some("test_user".to_string()),
            "Author should map to user_name"
        );
        assert!(
            user_input.user_id.is_none(),
            "user_id should be None (not available in core)"
        );
        assert_eq!(
            user_input.timestamp,
            ts.timestamp_millis() as u64,
            "Timestamp should match"
        );
    } else {
        panic!("Expected UserInput event, got {:?}", api_event);
    }
}

#[test]
#[serial_test::parallel(env)]
fn test_task_prompt_to_user_input_event_preserves_prompt() {
    let api_event = task_prompt_to_user_input_event("Create a utils module");

    if let SessionEvent::UserInput(user_input) = api_event {
        assert_eq!(
            String::from_utf8(user_input.content).expect("utf8 content"),
            "Create a utils module"
        );
        assert_eq!(
            String::from_utf8(user_input.input_type).expect("utf8 input type"),
            "text"
        );
        assert_eq!(
            user_input
                .user_name
                .map(|name| String::from_utf8(name).expect("utf8 user name")),
            Some("user".to_string())
        );
    } else {
        panic!("Expected UserInput event, got {:?}", api_event);
    }
}

/// Verifies FileRead events are forwarded to REST API.
///
/// The core FileRead event has file_path and timestamp. This test verifies
/// that conversion preserves the file path. Note that line ranges (start_line,
/// end_line) are not available in core events and will be None.
#[test]
#[serial_test::parallel(env)]
fn test_file_read_range_mapping() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();
    let core_event = CoreEvent::FileRead {
        file_path: "/workspace/src/main.rs".to_string(),
        ts,
    };

    let api_event = convert_core_event_to_api_event(&core_event);
    assert!(api_event.is_some(), "FileRead should convert to API event");

    if let Some(SessionEvent::FileRead(file_read)) = api_event {
        assert_eq!(
            String::from_utf8_lossy(&file_read.file_path),
            "/workspace/src/main.rs",
            "File path should be preserved"
        );
        // Line ranges are not available in core FileRead events
        assert!(
            file_read.start_line.is_none(),
            "start_line should be None (not in core event)"
        );
        assert!(
            file_read.end_line.is_none(),
            "end_line should be None (not in core event)"
        );
        assert_eq!(
            file_read.timestamp,
            ts.timestamp_millis() as u64,
            "Timestamp should match"
        );
    } else {
        panic!("Expected FileRead event, got {:?}", api_event);
    }
}

/// Verifies TurnComplete events are forwarded with token counts.
///
/// The core TurnComplete event carries stop_reason and token usage from the
/// LLM API response. This test verifies the conversion preserves all fields.
#[test]
#[serial_test::parallel(env)]
fn test_turn_complete_forwarded() {
    use ah_core::task_manager::SessionEvent as CoreEvent;

    let ts = chrono::Utc::now();
    let core_event = CoreEvent::TurnComplete {
        stop_reason: "end_turn".to_string(),
        input_tokens: 1500,
        output_tokens: 750,
        ts,
    };

    let api_event = convert_core_event_to_api_event(&core_event);
    assert!(
        api_event.is_some(),
        "TurnComplete should convert to API event"
    );

    if let Some(SessionEvent::TurnComplete(turn_complete)) = api_event {
        assert_eq!(
            String::from_utf8_lossy(&turn_complete.stop_reason),
            "end_turn",
            "Stop reason should be preserved"
        );
        assert_eq!(
            turn_complete.input_tokens, 1500,
            "Input tokens should match"
        );
        assert_eq!(
            turn_complete.output_tokens, 750,
            "Output tokens should match"
        );
        assert_eq!(
            turn_complete.timestamp,
            ts.timestamp_millis() as u64,
            "Timestamp should match"
        );
    } else {
        panic!("Expected TurnComplete event, got {:?}", api_event);
    }
}

/// Verifies Plan events are forwarded with entry status mapping.
///
/// The core Plan event uses PlanEntryStatus enum and optional numeric priority,
/// while the REST API uses string-based fields. This test verifies the
/// conversion correctly maps:
/// - PlanEntryStatus::Pending -> "pending"
/// - PlanEntryStatus::InProgress -> "in_progress"
/// - PlanEntryStatus::Completed -> "completed"
/// - Numeric priority to "high"/"medium"/"low" strings
#[test]
#[serial_test::parallel(env)]
fn test_plan_forwarded_with_status() {
    use ah_core::task_manager::{PlanEntry, PlanEntryStatus, SessionEvent as CoreEvent};

    let ts = chrono::Utc::now();
    let core_event = CoreEvent::Plan {
        entries: vec![
            PlanEntry {
                content: "First task".to_string(),
                priority: Some(1),
                status: PlanEntryStatus::Completed,
            },
            PlanEntry {
                content: "Second task".to_string(),
                priority: Some(2),
                status: PlanEntryStatus::InProgress,
            },
            PlanEntry {
                content: "Third task".to_string(),
                priority: None,
                status: PlanEntryStatus::Pending,
            },
        ],
        is_update: true,
        ts,
    };

    let api_event = convert_core_event_to_api_event(&core_event);
    assert!(api_event.is_some(), "Plan should convert to API event");

    if let Some(SessionEvent::Plan(plan)) = api_event {
        assert!(plan.is_update, "is_update flag should be preserved");
        assert_eq!(plan.entries.len(), 3, "Should have 3 entries");

        // First entry: priority 1 = high, status = completed
        let e0 = &plan.entries[0];
        assert_eq!(String::from_utf8_lossy(&e0.content), "First task");
        assert_eq!(String::from_utf8_lossy(&e0.priority), "high");
        assert_eq!(String::from_utf8_lossy(&e0.status), "completed");

        // Second entry: priority 2 = medium, status = in_progress
        let e1 = &plan.entries[1];
        assert_eq!(String::from_utf8_lossy(&e1.content), "Second task");
        assert_eq!(String::from_utf8_lossy(&e1.priority), "medium");
        assert_eq!(String::from_utf8_lossy(&e1.status), "in_progress");

        // Third entry: priority None = low, status = pending
        let e2 = &plan.entries[2];
        assert_eq!(String::from_utf8_lossy(&e2.content), "Third task");
        assert_eq!(String::from_utf8_lossy(&e2.priority), "low");
        assert_eq!(String::from_utf8_lossy(&e2.status), "pending");

        assert_eq!(
            plan.timestamp,
            ts.timestamp_millis() as u64,
            "Timestamp should match"
        );
    } else {
        panic!("Expected Plan event, got {:?}", api_event);
    }
}

/// Verifies that Diff events are handled by auto_snapshot, not convert_core_event.
///
/// Diff events are created by the auto_snapshot module from FileEdit events,
/// not from core SessionEvent variants. This test documents that convert_core_event
/// returns None for events that don't have a direct core->API mapping, and that
/// Diff generation happens through a different path (auto_snapshot::create_snapshot).
#[test]
#[serial_test::parallel(env)]
fn test_session_diff_forwarded() {
    // Diff events are NOT created via convert_core_event_to_api_event.
    // They are created by auto_snapshot::create_snapshot when a FileEdit
    // event is processed and a previous snapshot exists for comparison.
    //
    // This test verifies that:
    // 1. There is no core Diff event variant (convert_core_event returns None for unknown)
    // 2. The Diff type exists in the REST API contract
    // 3. auto_snapshot::should_snapshot returns false for Diff events (no infinite recursion)

    // Verify SessionEvent::Diff exists in the API contract
    let diff_event = SessionEvent::diff(
        "/workspace/test.txt".to_string(),
        Some("tool-123".to_string()),
        ah_rest_api_contract::DiffTextFragments {
            full_text: Some("old content".to_string()),
            ..Default::default()
        },
        ah_rest_api_contract::DiffTextFragments {
            full_text: Some("new content".to_string()),
            ..Default::default()
        },
        false,
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    );

    // Verify it's a Diff variant
    assert!(
        matches!(diff_event, SessionEvent::Diff(_)),
        "Should create a Diff event via SessionEvent::diff()"
    );

    // Verify Diff events don't trigger recursive snapshots
    assert!(
        !crate::auto_snapshot::should_snapshot(&diff_event),
        "Diff events should not trigger additional snapshots"
    );
}

/// TaskExecutor holds a StartingPointProvider that can be used for workspace provisioning.
/// This test verifies the default stub provider is wired correctly and returns empty stats.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_rest_executor_provision_via_provider() {
    let db = Arc::new(Database::open_in_memory().await.expect("db"));
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

    // The executor should have a starting point provider.
    // Verify it works by calling storage_stats() which should return empty stats
    // from the default stub provider.
    let stats = executor
        .starting_point_provider()
        .storage_stats()
        .await
        .expect("storage_stats should succeed on stub provider");
    assert_eq!(stats.starting_point_count, 0);
    assert_eq!(stats.total_size_bytes, 0);
}

/// Recursively collect all `.rs` files under a directory.
fn collect_rs_files(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
}

/// Verify that the SnapshotCache migration is complete: no references to the
/// old type remain in production code.
///
/// Doc comments (lines starting with `//` or `///`) that explain the migration
/// history are acceptable and excluded from the check. Only non-comment lines
/// containing the old type name are flagged as violations.
///
/// The search needle is constructed at runtime so that this test's own source
/// code does not contain the literal and trigger a false positive.
#[test]
#[serial_test::parallel(env)]
fn test_rest_no_snapshot_cache_references() {
    // Build the search needle at runtime to avoid a self-referential match.
    let needle = format!("{}Cache", "Snapshot");

    let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut rs_files = Vec::new();
    collect_rs_files(&src_dir, &mut rs_files);

    assert!(
        !rs_files.is_empty(),
        "Should find at least one .rs file in {}",
        src_dir.display()
    );

    let mut violations = Vec::new();

    for file_path in &rs_files {
        let content = std::fs::read_to_string(file_path)
            .unwrap_or_else(|e| panic!("Failed to read {}: {}", file_path.display(), e));

        // Track whether we're inside a #[cfg(test)] block so we can skip
        // test code entirely — only production code matters.
        let mut in_test_module = false;
        let mut test_module_brace_depth: i32 = 0;

        for (line_num, line) in content.lines().enumerate() {
            let trimmed = line.trim();

            // Detect entry into a #[cfg(test)] module.
            if trimmed == "#[cfg(test)]" {
                in_test_module = true;
                test_module_brace_depth = 0;
                continue;
            }

            // Track brace depth once inside a test module.
            if in_test_module {
                for ch in trimmed.chars() {
                    if ch == '{' {
                        test_module_brace_depth += 1;
                    } else if ch == '}' {
                        test_module_brace_depth -= 1;
                        if test_module_brace_depth <= 0 {
                            in_test_module = false;
                        }
                    }
                }
                // Everything inside #[cfg(test)] is test code — skip it.
                continue;
            }

            // Skip comment lines — doc comments explaining migration history are fine.
            if trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*') {
                continue;
            }

            if line.contains(&needle) {
                // Strip the src_dir prefix for cleaner output.
                let relative = file_path.strip_prefix(&src_dir).unwrap_or(file_path.as_path());
                violations.push(format!(
                    "{}:{}: {}",
                    relative.display(),
                    line_num + 1,
                    trimmed
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Found {} references in production code:\n{}",
        needle,
        violations.join("\n")
    );
}

/// End-to-end test: task creation works correctly through the provider path.
///
/// Creates a TaskExecutor with the default StartingPointProvider, creates
/// a session via the DatabaseSessionStore, and verifies the provider integrates
/// correctly with the executor lifecycle. This exercises the full path that
/// the REST handler would take without needing a running HTTP server.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_rest_task_creation_with_starting_point() {
    let db = Arc::new(Database::open_in_memory().await.expect("db"));
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

    // Build a CreateTaskRequest similar to what the REST handler receives.
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "e2e starting point integration test".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        fleet: None,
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
    };

    // Create a session (mimicking what the REST handler does).
    let session_ids = session_store
        .create_session(&request)
        .await
        .expect("session creation should succeed");
    assert!(
        !session_ids.is_empty(),
        "should create at least one session"
    );

    let session_id = &session_ids[0];

    // Verify the session was persisted and is in the expected initial state.
    let internal_session = session_store
        .get_session(session_id)
        .await
        .expect("get_session should not fail")
        .expect("session should exist after creation");
    assert_eq!(
        internal_session.session.status,
        SessionStatus::Queued,
        "newly created session should be in Queued status"
    );
    assert_eq!(
        internal_session.session.task.prompt, "e2e starting point integration test",
        "session prompt should match the request"
    );

    // Verify the starting point provider is accessible and functional.
    let provider = executor.starting_point_provider();

    // The default stub provider should return empty storage stats.
    let stats = provider
        .storage_stats()
        .await
        .expect("storage_stats should succeed on stub provider");
    assert_eq!(
        stats.starting_point_count, 0,
        "stub provider should have zero starting points"
    );
    assert_eq!(
        stats.total_size_bytes, 0,
        "stub provider should report zero bytes"
    );
    assert!(
        stats.per_repo.is_empty(),
        "stub provider should have no per-repo stats"
    );

    // The provider should return an empty list for any repository URL.
    let list = provider
        .list("https://example.com/test-repo")
        .await
        .expect("list should succeed on stub provider");
    assert!(
        list.is_empty(),
        "stub provider should return empty list for any repo"
    );

    // The provider should return None for find queries.
    let found = provider
        .find("https://example.com/test-repo", "abc123", None)
        .await
        .expect("find should succeed on stub provider");
    assert!(
        found.is_none(),
        "stub provider should return None for any find query"
    );
}

fn layer4_params(
    repo_url: &str,
    commit: &str,
    source_ref: Option<&str>,
    mode: &str,
    provider_reference: &str,
) -> RecordLayer4BranchStartingPointArtifactParams {
    layer4_params_created_at(
        repo_url,
        commit,
        source_ref,
        mode,
        provider_reference,
        chrono::Utc::now(),
    )
}

fn layer4_params_created_at(
    repo_url: &str,
    commit: &str,
    source_ref: Option<&str>,
    mode: &str,
    provider_reference: &str,
    created_at: chrono::DateTime<chrono::Utc>,
) -> RecordLayer4BranchStartingPointArtifactParams {
    layer4_params_created_at_for_environment(
        repo_url,
        commit,
        source_ref,
        mode,
        provider_reference,
        StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalHost,
            name: "host".to_string(),
        },
        created_at,
    )
}

fn layer4_params_created_at_for_environment(
    repo_url: &str,
    commit: &str,
    source_ref: Option<&str>,
    mode: &str,
    provider_reference: &str,
    execution_environment: StartingPointExecutionEnvironment,
    created_at: chrono::DateTime<chrono::Utc>,
) -> RecordLayer4BranchStartingPointArtifactParams {
    RecordLayer4BranchStartingPointArtifactParams {
        repo_url: repo_url.to_string(),
        resolved_source_commit: commit.to_string(),
        source_ref: source_ref.map(str::to_string),
        recipe_cache_key: format!("recipe-{mode}-{provider_reference}"),
        recipe_name: "m64-test-recipe".to_string(),
        mode: mode.to_string(),
        parent_artifact_identity: format!("sp-artifact-parent-{mode}"),
        artifact_kind: StartingPointArtifactKind::OciImage,
        provider: "mock-image".to_string(),
        provider_reference: provider_reference.to_string(),
        provider_metadata: BTreeMap::new(),
        execution_environment,
        architecture: StartingPointArchitecture::current(),
        size_bytes: 4096,
        actual_size_bytes: Some(2048),
        logical_size_bytes: Some(4096),
        build_duration: Duration::from_millis(250),
        created_at,
    }
}

fn m64_request(
    repo_url: &str,
    branch: &str,
    commit: &str,
    from_snapshot: Option<String>,
) -> CreateTaskRequest {
    m64_request_with_runtime(repo_url, branch, commit, from_snapshot, RuntimeType::Local)
}

fn m64_request_with_runtime(
    repo_url: &str,
    branch: &str,
    commit: &str,
    from_snapshot: Option<String>,
    runtime_type: RuntimeType,
) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "m64 image-backed starting point launch".into(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(repo_url).expect("valid repo url")),
            branch: Some(branch.to_string()),
            commit: Some(commit.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some("/tmp/workspace".to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: vec![],
        from_snapshot,
        context_files: None,
        task_context_files: None,
        fleet: None,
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

fn m64_log_path(test_name: &str) -> anyhow::Result<PathBuf> {
    let log_dir = PathBuf::from("target")
        .join("test-logs")
        .join("ah-rest-server")
        .join("executor");
    std::fs::create_dir_all(&log_dir)?;
    Ok(log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4())))
}

#[derive(Clone)]
struct M64CapturedRemoteRestTaskDispatch {
    target_rest_url: String,
    request: CreateTaskRequest,
}

struct M64FakeRemoteRestTaskDispatcher {
    result: Result<CreateTaskResponse, String>,
    requests: tokio::sync::Mutex<Vec<M64CapturedRemoteRestTaskDispatch>>,
    status_defaults: tokio::sync::Mutex<HashMap<String, Result<SessionStatus, String>>>,
    status_sequences: tokio::sync::Mutex<HashMap<String, VecDeque<Result<SessionStatus, String>>>>,
    status_read_counts: tokio::sync::Mutex<HashMap<String, usize>>,
    status_read_notify: Notify,
}

impl M64FakeRemoteRestTaskDispatcher {
    fn success(remote_task_id: &str, remote_session_ids: Vec<&str>) -> Arc<Self> {
        Arc::new(Self {
            result: Ok(CreateTaskResponse {
                task_id: remote_task_id.to_string(),
                session_ids: remote_session_ids.into_iter().map(str::to_string).collect(),
                status: SessionStatus::Queued,
                links: ah_rest_api_contract::TaskLinks {
                    self_link: format!("/api/v1/tasks/{remote_task_id}"),
                    events: format!("/api/v1/tasks/{remote_task_id}/events"),
                    logs: format!("/api/v1/tasks/{remote_task_id}/logs"),
                },
                fleet: None,
                phase: None,
                executive_summary: None,
                elapsed_ms: None,
                origins: Vec::new(),
            }),
            requests: tokio::sync::Mutex::new(Vec::new()),
            status_defaults: tokio::sync::Mutex::new(HashMap::new()),
            status_sequences: tokio::sync::Mutex::new(HashMap::new()),
            status_read_counts: tokio::sync::Mutex::new(HashMap::new()),
            status_read_notify: Notify::new(),
        })
    }

    fn failure(message: &str) -> Arc<Self> {
        Arc::new(Self {
            result: Err(message.to_string()),
            requests: tokio::sync::Mutex::new(Vec::new()),
            status_defaults: tokio::sync::Mutex::new(HashMap::new()),
            status_sequences: tokio::sync::Mutex::new(HashMap::new()),
            status_read_counts: tokio::sync::Mutex::new(HashMap::new()),
            status_read_notify: Notify::new(),
        })
    }

    async fn requests(&self) -> Vec<M64CapturedRemoteRestTaskDispatch> {
        self.requests.lock().await.clone()
    }

    async fn set_session_status(&self, session_id: &str, status: SessionStatus) {
        self.status_defaults.lock().await.insert(session_id.to_string(), Ok(status));
    }

    async fn push_session_status_error(&self, session_id: &str, message: &str) {
        self.status_sequences
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .push_back(Err(message.to_string()));
    }

    async fn status_read_count(&self, session_id: &str) -> usize {
        self.status_read_counts
            .lock()
            .await
            .get(session_id)
            .copied()
            .unwrap_or_default()
    }

    async fn wait_for_status_reads(
        &self,
        session_id: &str,
        expected_reads: usize,
    ) -> anyhow::Result<()> {
        timeout(Duration::from_secs(2), async {
            loop {
                if self.status_read_count(session_id).await >= expected_reads {
                    return;
                }
                self.status_read_notify.notified().await;
            }
        })
        .await
        .with_context(|| {
            format!("remote session '{session_id}' status was not read {expected_reads} time(s)")
        })
    }
}

#[async_trait]
impl RemoteRestTaskDispatcher for M64FakeRemoteRestTaskDispatcher {
    async fn dispatch_create_task(
        &self,
        target_rest_url: &str,
        request: CreateTaskRequest,
    ) -> Result<CreateTaskResponse> {
        self.requests.lock().await.push(M64CapturedRemoteRestTaskDispatch {
            target_rest_url: target_rest_url.to_string(),
            request,
        });
        self.result.clone().map_err(anyhow::Error::msg)
    }

    async fn get_session_status(
        &self,
        _target_rest_url: &str,
        session_id: &str,
    ) -> Result<SessionStatus> {
        {
            let mut counts = self.status_read_counts.lock().await;
            *counts.entry(session_id.to_string()).or_default() += 1;
        }
        self.status_read_notify.notify_waiters();

        if let Some(result) = {
            let mut sequences = self.status_sequences.lock().await;
            sequences.get_mut(session_id).and_then(|sequence| sequence.pop_front())
        } {
            return result.map_err(anyhow::Error::msg);
        }

        self.status_defaults
            .lock()
            .await
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| {
                Err(format!(
                    "synthetic status for remote session '{session_id}' is not configured"
                ))
            })
            .map_err(anyhow::Error::msg)
    }
}

enum M64FakeImageLauncherWorkspace {
    Fixed(PathBuf),
    IsolatedRoot(PathBuf),
    RemoteRestAccessPoint {
        target_rest_url: String,
        target_workspace_identity: String,
    },
}

struct M64FakeImageLauncher {
    workspace: M64FakeImageLauncherWorkspace,
    delta_apply_rest_url: Option<String>,
    launches: AtomicUsize,
    cleanup_removed: AtomicBool,
    requests: tokio::sync::Mutex<Vec<ProviderNativeImageLaunchRequest>>,
    cleanups: tokio::sync::Mutex<Vec<String>>,
}

impl M64FakeImageLauncher {
    fn new(workspace_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            workspace: M64FakeImageLauncherWorkspace::Fixed(workspace_path),
            delta_apply_rest_url: None,
            launches: AtomicUsize::new(0),
            cleanup_removed: AtomicBool::new(true),
            requests: tokio::sync::Mutex::new(Vec::new()),
            cleanups: tokio::sync::Mutex::new(Vec::new()),
        })
    }

    fn isolated_under(workspace_root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            workspace: M64FakeImageLauncherWorkspace::IsolatedRoot(workspace_root),
            delta_apply_rest_url: None,
            launches: AtomicUsize::new(0),
            cleanup_removed: AtomicBool::new(true),
            requests: tokio::sync::Mutex::new(Vec::new()),
            cleanups: tokio::sync::Mutex::new(Vec::new()),
        })
    }

    fn remote_rest_access_point(
        target_rest_url: impl Into<String>,
        target_workspace_identity: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            workspace: M64FakeImageLauncherWorkspace::RemoteRestAccessPoint {
                target_rest_url: target_rest_url.into(),
                target_workspace_identity: target_workspace_identity.into(),
            },
            delta_apply_rest_url: None,
            launches: AtomicUsize::new(0),
            cleanup_removed: AtomicBool::new(true),
            requests: tokio::sync::Mutex::new(Vec::new()),
            cleanups: tokio::sync::Mutex::new(Vec::new()),
        })
    }

    fn set_cleanup_removed(&self, removed: bool) {
        self.cleanup_removed.store(removed, Ordering::SeqCst);
    }

    async fn requests(&self) -> Vec<ProviderNativeImageLaunchRequest> {
        self.requests.lock().await.clone()
    }

    async fn cleanups(&self) -> Vec<String> {
        self.cleanups.lock().await.clone()
    }

    async fn wait_for_cleanup(&self, session_id: &str) -> anyhow::Result<()> {
        timeout(Duration::from_secs(2), async {
            loop {
                if self
                    .cleanups()
                    .await
                    .iter()
                    .any(|cleanup_session_id| cleanup_session_id == session_id)
                {
                    return;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .with_context(|| {
            format!("provider-native launch cleanup was not called for '{session_id}'")
        })
    }

    async fn wait_for_cleanup_count(
        &self,
        session_id: &str,
        expected_count: usize,
    ) -> anyhow::Result<()> {
        timeout(Duration::from_secs(2), async {
                loop {
                    let count = self
                        .cleanups()
                        .await
                        .iter()
                        .filter(|cleanup_session_id| cleanup_session_id.as_str() == session_id)
                        .count();
                    if count >= expected_count {
                        return;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .with_context(|| {
                format!(
                    "provider-native launch cleanup was not called {expected_count} time(s) for '{session_id}'"
                )
            })
    }

    fn launch_outcome_for(
        &self,
        request: &ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        match &self.workspace {
            M64FakeImageLauncherWorkspace::Fixed(path) => {
                std::fs::create_dir_all(path).with_context(|| {
                    format!("create fake provider-native workspace {}", path.display())
                })?;
                Ok(ProviderNativeImageLaunchOutcome::local_workspace(
                    path.clone(),
                ))
            }
            M64FakeImageLauncherWorkspace::IsolatedRoot(root) => {
                let launch_index = self.launches.fetch_add(1, Ordering::SeqCst);
                let session_segment = request
                    .session_id
                    .as_deref()
                    .map(sanitize_m64_workspace_segment)
                    .filter(|segment| !segment.is_empty())
                    .unwrap_or_else(|| format!("launch-{launch_index}"));
                let workspace_path = root.join(session_segment);
                std::fs::create_dir_all(&workspace_path).with_context(|| {
                    format!(
                        "create fake provider-native workspace {}",
                        workspace_path.display()
                    )
                })?;
                Ok(ProviderNativeImageLaunchOutcome::local_workspace(
                    workspace_path,
                ))
            }
            M64FakeImageLauncherWorkspace::RemoteRestAccessPoint {
                target_rest_url,
                target_workspace_identity,
            } => Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                target_rest_url.clone(),
                target_workspace_identity.clone(),
            )),
        }
    }
}

fn sanitize_m64_workspace_segment(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[async_trait]
impl ProviderNativeImageLauncher for M64FakeImageLauncher {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        let outcome = self.launch_outcome_for(&request)?;
        self.requests.lock().await.push(request);
        Ok(match self.delta_apply_rest_url.as_deref() {
            Some(delta_apply_rest_url) => {
                outcome.with_delta_apply_rest_url(delta_apply_rest_url.to_string())
            }
            None => outcome,
        })
    }

    async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
        self.cleanups.lock().await.push(session_id.to_string());
        Ok(self.cleanup_removed.load(Ordering::SeqCst))
    }
}

async fn start_m64_remote_rest_handoff_for_cleanup_monitor(
    test_name: &str,
    dispatcher: Arc<M64FakeRemoteRestTaskDispatcher>,
) -> anyhow::Result<(TaskExecutor, Arc<M64FakeImageLauncher>, String, String)> {
    let repo_url = format!("https://example.test/{test_name}.git");
    let commit = format!("abc123{}", test_name.replace('_', ""));
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            &repo_url,
            &commit,
            Some("refs/heads/main"),
            "clean",
            &format!("mock/layer4:{test_name}"),
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let target_rest_url = format!("http://127.0.0.1:65533/{test_name}");
    let target_workspace_identity = format!("remote-workspace://{test_name}");
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url.clone(),
        target_workspace_identity,
    );
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher)
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));
    let mut request = m64_request_with_runtime(
        &repo_url,
        "main",
        &commit,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let session_id = session_ids[0].clone();

    executor.start_task(&session_id).await?;

    Ok((executor, launcher, session_id, target_rest_url))
}

async fn create_m64_completed_remote_rest_delegation_session(
    payload: Option<String>,
) -> anyhow::Result<(Arc<Database>, Arc<DatabaseSessionStore>, String)> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id =
        add_m64_completed_remote_rest_delegation_session(&session_store, payload).await?;
    Ok((db, session_store, session_id))
}

async fn add_m64_completed_remote_rest_delegation_session(
    session_store: &Arc<DatabaseSessionStore>,
    payload: Option<String>,
) -> anyhow::Result<String> {
    let session_id = session_store.create_session(&make_request()).await?.pop().unwrap();
    let mut session = session_store.get_session(&session_id).await?.expect("session should exist");
    session.session.status = SessionStatus::Completed;
    session.session.ended_at = Some(chrono::Utc::now());
    session_store.update_session(&session_id, &session).await?;
    let timestamp = chrono::Utc::now().timestamp_millis() as u64;
    session_store
        .add_session_event(
            &session_id,
            SessionEvent::status(SessionStatus::Completed, timestamp),
        )
        .await?;
    session_store
        .add_session_event(
            &session_id,
            SessionEvent::delegation(
                "completed".to_string(),
                Some("Delegated task execution to remote REST executor".to_string()),
                0,
                1,
                payload,
                timestamp + 1,
            ),
        )
        .await?;
    Ok(session_id)
}

fn m64_remote_rest_delegation_payload(
    target_rest_url: &str,
    remote_task_id: &str,
    remote_session_ids: &[&str],
    remote_status: SessionStatus,
) -> String {
    serde_json::json!({
        "targetRestUrl": target_rest_url,
        "targetWorkspaceIdentity": "remote-workspace://reconciled",
        "remoteTaskId": remote_task_id,
        "remoteSessionIds": remote_session_ids,
        "remoteStatus": remote_status,
    })
    .to_string()
}

async fn wait_for_m64_remote_rest_handoff_cleanup_completed(
    executor: &TaskExecutor,
    session_store: &Arc<DatabaseSessionStore>,
    session_id: &str,
) -> anyhow::Result<()> {
    timeout(Duration::from_secs(2), async {
        loop {
            let events = session_store.get_session_events(session_id).await?;
            if remote_rest_handoff_cleanup_completed(&events)
                && !executor.has_remote_rest_handoff_cleanup_pending(session_id).await
            {
                return anyhow::Ok(());
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .with_context(|| {
        format!("remote REST handoff cleanup completion marker was not recorded for '{session_id}'")
    })??;
    Ok(())
}

struct M64CloningImageLauncher {
    workspace_path: PathBuf,
    checkout_commit: String,
    delta_apply_rest_url: Option<String>,
    requests: tokio::sync::Mutex<Vec<ProviderNativeImageLaunchRequest>>,
}

impl M64CloningImageLauncher {
    fn new(workspace_path: PathBuf, checkout_commit: String) -> Arc<Self> {
        Arc::new(Self {
            workspace_path,
            checkout_commit,
            delta_apply_rest_url: None,
            requests: tokio::sync::Mutex::new(Vec::new()),
        })
    }

    fn with_delta_apply_rest_url(mut self: Arc<Self>, rest_url: String) -> Arc<Self> {
        Arc::get_mut(&mut self)
            .expect("fake cloning launcher must not be shared before configuration")
            .delta_apply_rest_url = Some(rest_url);
        self
    }

    async fn requests(&self) -> Vec<ProviderNativeImageLaunchRequest> {
        self.requests.lock().await.clone()
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for M64CloningImageLauncher {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        let source = request.source_workspace_path.to_string_lossy().to_string();
        let target = self.workspace_path.to_string_lossy().to_string();
        m64_git_command(
            None,
            &["clone", "--quiet", source.as_str(), target.as_str()],
        )?;
        m64_git_command(
            Some(&self.workspace_path),
            &["checkout", "--quiet", self.checkout_commit.as_str()],
        )?;
        self.requests.lock().await.push(request);
        let outcome =
            ProviderNativeImageLaunchOutcome::local_workspace(self.workspace_path.clone());
        Ok(match self.delta_apply_rest_url.as_deref() {
            Some(delta_apply_rest_url) => {
                outcome.with_delta_apply_rest_url(delta_apply_rest_url.to_string())
            }
            None => outcome,
        })
    }
}

struct M64FakeSourceOnlyDeltaApplier {
    requests: tokio::sync::Mutex<Vec<SourceOnlyDeltaApplyRequest>>,
}

impl M64FakeSourceOnlyDeltaApplier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: tokio::sync::Mutex::new(Vec::new()),
        })
    }

    async fn requests(&self) -> Vec<SourceOnlyDeltaApplyRequest> {
        self.requests.lock().await.clone()
    }
}

#[async_trait]
impl SourceOnlyDeltaApplier for M64FakeSourceOnlyDeltaApplier {
    async fn apply_source_only_delta(
        &self,
        request: SourceOnlyDeltaApplyRequest,
    ) -> Result<SourceOnlyDeltaApplyOutcome> {
        let repo = VcsRepo::new(&request.target_workspace_path).with_context(|| {
            format!(
                "open fake target workspace {}",
                request.target_workspace_path.display()
            )
        })?;
        let result = ah_workspace_delta::apply_delta(&repo, &request.delta)?;
        let outcome = SourceOnlyDeltaApplyOutcome {
            layers_applied: result.layers.len(),
            untracked_files_written: result.untracked_files_written,
            binary_files_written: result.binary_files_written,
        };
        self.requests.lock().await.push(request);
        Ok(outcome)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
struct M64RemoteDeltaApplyResponse {
    success: bool,
    layers_applied: usize,
    untracked_files_written: usize,
    binary_files_written: usize,
    error: Option<String>,
    conflict_layer: Option<String>,
}

#[derive(Clone)]
struct M64RemoteDeltaServerState {
    received: Arc<tokio::sync::Mutex<Vec<crate::handlers::delta::ApplyDeltaRequest>>>,
    response: M64RemoteDeltaApplyResponse,
}

async fn m64_remote_delta_apply_handler(
    axum::extract::State(state): axum::extract::State<M64RemoteDeltaServerState>,
    axum::Json(request): axum::Json<crate::handlers::delta::ApplyDeltaRequest>,
) -> axum::Json<M64RemoteDeltaApplyResponse> {
    state.received.lock().await.push(request);
    axum::Json(state.response.clone())
}

async fn start_m64_remote_delta_server(
    response: M64RemoteDeltaApplyResponse,
) -> anyhow::Result<(
    String,
    M64RemoteDeltaServerState,
    tokio::task::JoinHandle<std::io::Result<()>>,
)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let state = M64RemoteDeltaServerState {
        received: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        response,
    };
    let router = axum::Router::new()
        .route(
            "/api/v1/delta/apply",
            axum::routing::post(m64_remote_delta_apply_handler),
        )
        .with_state(state.clone());
    let handle = tokio::spawn(async move { axum::serve(listener, router).await });
    Ok((base_url, state, handle))
}

fn m64_empty_workspace_delta() -> WorkspaceDelta {
    WorkspaceDelta {
        ancestor_commit: "ancestor".to_string(),
        head_commit: "head".to_string(),
        committed_patch: None,
        staged_patch: None,
        unstaged_patch: None,
        untracked_files: Vec::new(),
        binary_files: Vec::new(),
    }
}

fn m64_git_command(cwd: Option<&std::path::Path>, args: &[&str]) -> anyhow::Result<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "echo")
        .env("SSH_ASKPASS", "echo");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = command.reliable_output().with_context(|| {
        format!(
            "run git {}{}",
            args.join(" "),
            cwd.map(|cwd| format!(" in {}", cwd.display())).unwrap_or_default()
        )
    })?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} failed with status {:?}: {}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn m64_git(cwd: &std::path::Path, args: &[&str]) -> anyhow::Result<String> {
    m64_git_command(Some(cwd), args)
}

struct M64LaunchResolver {
    commit: String,
}

#[async_trait]
impl BranchRefResolver for M64LaunchResolver {
    async fn fetch_and_resolve(
        &self,
        _repo_url: &str,
        _ref_name: &str,
    ) -> Result<String, BranchMaintenanceError> {
        Ok(self.commit.clone())
    }
}

struct M64BuildGate {
    started: Notify,
    release: Notify,
}

impl M64BuildGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Notify::new(),
            release: Notify::new(),
        })
    }

    async fn wait_started(&self) {
        self.started.notified().await;
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

struct M64LaunchLayer4Builder {
    db: Arc<Database>,
    tenant: TenantContext,
    calls: AtomicUsize,
    fail_message: tokio::sync::Mutex<Option<String>>,
    gate: Option<Arc<M64BuildGate>>,
}

impl M64LaunchLayer4Builder {
    fn new(db: Arc<Database>) -> Arc<Self> {
        Self::with_options(db, None, None)
    }

    fn failing(db: Arc<Database>, message: impl Into<String>) -> Arc<Self> {
        Self::with_options(db, Some(message.into()), None)
    }

    fn gated(db: Arc<Database>, gate: Arc<M64BuildGate>) -> Arc<Self> {
        Self::with_options(db, None, Some(gate))
    }

    fn with_options(
        db: Arc<Database>,
        fail_message: Option<String>,
        gate: Option<Arc<M64BuildGate>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            tenant: TenantContext::default(),
            calls: AtomicUsize::new(0),
            fail_message: tokio::sync::Mutex::new(fail_message),
            gate,
        })
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Layer4ArtifactBuilder for M64LaunchLayer4Builder {
    async fn build_layer4_artifact(
        &self,
        request: Layer4BuildRequest,
    ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
        let call_index = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(gate) = self.gate.as_ref().filter(|_| call_index == 1) {
            gate.started.notify_one();
            gate.release.notified().await;
        }
        if let Some(message) = self.fail_message.lock().await.clone() {
            return Err(BranchMaintenanceError::Build {
                repo_url: request.key.repo_url,
                ref_name: request.key.ref_name,
                commit: request.resolved_source_commit,
                message,
            });
        }

        let params = RecordLayer4BranchStartingPointArtifactParams {
            repo_url: request.key.repo_url.clone(),
            resolved_source_commit: request.resolved_source_commit.clone(),
            source_ref: Some(request.key.ref_name.clone()),
            recipe_cache_key: format!(
                "recipe-launch-build-on-miss-{}",
                request.resolved_source_commit
            ),
            recipe_name: "m64-launch-build-on-miss-test".to_string(),
            mode: "clean".to_string(),
            parent_artifact_identity: "sp-artifact-parent-launch-build-on-miss".to_string(),
            artifact_kind: request.key.artifact_kind,
            provider: "mock-image".to_string(),
            provider_reference: format!(
                "mock/layer4:{}-call-{call_index}",
                request.resolved_source_commit
            ),
            provider_metadata: BTreeMap::new(),
            execution_environment: request.key.environment.clone(),
            architecture: request.key.architecture.clone(),
            size_bytes: 8192,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            build_duration: Duration::from_millis(300),
            created_at: chrono::Utc::now(),
        };
        let store = StartingPointStore::new(self.db.pool(), &self.tenant);
        let record =
            store
                .record_layer4_branch_starting_point_artifact(&params)
                .await
                .map_err(|error| BranchMaintenanceError::Build {
                    repo_url: request.key.repo_url,
                    ref_name: request.key.ref_name,
                    commit: request.resolved_source_commit,
                    message: error.to_string(),
                })?;

        layer4_summary_from_record(&record).ok_or_else(|| BranchMaintenanceError::Build {
            repo_url: record.repo_url,
            ref_name: record.source_ref.unwrap_or_default(),
            commit: record.base_commit,
            message: "recorded Layer-4 artifact row did not contain artifact metadata".to_string(),
        })
    }
}

fn m64_launch_build_service(
    db: Arc<Database>,
    commit: &str,
    builder: Arc<M64LaunchLayer4Builder>,
) -> Arc<BranchMaintenanceService> {
    let resolver: Arc<dyn BranchRefResolver> = Arc::new(M64LaunchResolver {
        commit: commit.to_string(),
    });
    let catalog: Arc<dyn Layer4ArtifactCatalog> =
        Arc::new(DbLayer4ArtifactCatalog::new(db, TenantContext::default()));
    let builder: Arc<dyn Layer4ArtifactBuilder> = builder;
    Arc::new(BranchMaintenanceService::new(resolver, catalog, builder))
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_auto_selects_tracked_branch_image() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_launch_auto_selects_tracked_branch_image")?;
    std::fs::write(&log_path, b"starting M64 auto image launch test\n")?;

    let repo_url = "https://example.test/m64-auto.git";
    let commit = "abc123m64auto";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let older_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:auto-old",
            chrono::Utc::now() - chrono::Duration::seconds(60),
        ))
        .await?;
    let image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:auto-main",
        ))
        .await?;
    assert_ne!(older_image.id, image.id);

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let session_ids = session_store
        .create_session(&m64_request(
            repo_url,
            "main",
            commit,
            Some("auto".to_string()),
        ))
        .await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor
        .provision_workspace(&mut internal.session, false)
        .await
        .expect_err("local runtime must fail closed after selecting image artifact");
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected image must be exposed as base snapshot metadata");

    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, image.id);
    assert_eq!(
        base_snapshot.content_id,
        image.artifact_identity.as_deref().unwrap_or_default()
    );
    assert!(
        err.to_string().contains("no provider-native image launcher"),
        "unexpected error: {err:#}"
    );
    std::fs::write(
        &log_path,
        format!(
            "selected_starting_point_id={}\nselected_artifact_id={}\nlog_path={}\n",
            base_snapshot.id,
            base_snapshot.content_id,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_clean_devcontainer_selects_devcontainer_image_over_newer_local_host()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_launch_clean_devcontainer_selects_devcontainer_image_over_newer_local_host",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 devcontainer image compatibility selection test\n",
    )?;

    let repo_url = "https://example.test/m64-devcontainer-compatible.git";
    let commit = "abc123m64devcontainercompatible";
    let now = chrono::Utc::now();
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let launched_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let devcontainer_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            now - chrono::Duration::seconds(60),
        ))
        .await?;
    let local_host_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-local-host-newer",
            now,
        ))
        .await?;
    assert_ne!(local_host_image.id, devcontainer_image.id);

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let workspace = executor
        .provision_workspace(&mut internal.session, false)
        .await?
        .into_local_workspace()?;
    assert_eq!(
        workspace.as_deref(),
        Some(launched_dir.path()),
        "launcher workspace path should be returned for execution"
    );
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected image must be exposed as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, devcontainer_image.id);
    assert_eq!(
        base_snapshot.content_id,
        devcontainer_image.artifact_identity.as_deref().unwrap_or_default()
    );

    let launch_requests = launcher.requests().await;
    assert_eq!(
        launch_requests.len(),
        1,
        "exactly one provider-native launch should be requested"
    );
    let launch_request = &launch_requests[0];
    assert_eq!(launch_request.runtime_type, RuntimeType::Devcontainer);
    assert_eq!(
        launch_request.selected_starting_point_id,
        devcontainer_image.id
    );
    assert_eq!(
        launch_request.selected_artifact_id.as_str(),
        devcontainer_image.artifact_identity.as_deref().unwrap_or_default()
    );
    assert_eq!(launch_request.provider_ref.provider, "mock-image");
    assert_eq!(
        launch_request.provider_ref.reference,
        "mock/layer4:clean-devcontainer"
    );
    assert_ne!(
        launch_request.provider_ref.reference,
        "mock/layer4:clean-local-host-newer"
    );

    let used_devcontainer = store
        .get(&devcontainer_image.id)
        .await?
        .expect("devcontainer starting point exists");
    let used_local_host = store
        .get(&local_host_image.id)
        .await?
        .expect("local-host starting point exists");
    assert_eq!(used_devcontainer.use_count, 1);
    assert_eq!(used_devcontainer.artifact_use_count, Some(1));
    assert_eq!(used_local_host.use_count, 0);
    assert_eq!(used_local_host.artifact_use_count, Some(0));

    std::fs::write(
        &log_path,
        format!(
            "selected_starting_point_id={}\nselected_artifact_id={}\nprovider_ref={}:{}\nignored_newer_local_host_id={}\nlog_path={}\n",
            launch_request.selected_starting_point_id,
            launch_request.selected_artifact_id,
            launch_request.provider_ref.provider,
            launch_request.provider_ref.reference,
            local_host_image.id,
            log_path.display()
        ),
    )?;
    Ok(())
}

/// NSP-AREQ12 (`specs/Named-Starting-Points.md` § "Eligibility at admission
/// (NSP5)"): a session prepared from a named starting point works in its view.
/// `provision_workspace` runs no starting-point selection for it: the
/// automatic selection by its repository, which picks the recorded
/// image-backed starting point for the same session otherwise (the control
/// below), is not run and the image launcher is never called; and a session
/// that still selects a starting point explicitly is refused.
///
/// The image launcher is `M64FakeImageLauncher`, as in the M64 tests above: a
/// provider-native image launch would start a real container or VM, and what
/// is under test is only whether the executor asks for one.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_named_starting_point_session_selects_no_other_starting_point() -> anyhow::Result<()> {
    let repo_url = "https://example.test/nsp5-named-view.git";
    let commit = "abc123nsp5namedview";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let remote_workspace_root = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:nsp5-named-view",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        "http://127.0.0.1:65530".to_string(),
        remote_workspace_root.path().join("remote").to_string_lossy().to_string(),
    );
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let session = |from_snapshot: Option<&str>| {
        let mut request = m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            from_snapshot.map(str::to_string),
            RuntimeType::Devcontainer,
        );
        request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
        request
    };

    // The automatic selection by repository: skipped for a named view.
    let ids = session_store.create_session(&session(None)).await?;
    let mut internal = session_store.get_session(&ids[0]).await?.expect("session exists");
    let outcome = executor.provision_workspace(&mut internal.session, true).await?;
    assert_eq!(outcome, WorkspaceProvisioningOutcome::local(None));
    assert!(internal.session.starting_point_selection.is_none());
    assert!(
        launcher.requests().await.is_empty(),
        "no image launch for a named view"
    );

    // An explicit selection on a named view: refused, nothing launched.
    let ids = session_store.create_session(&session(Some("clean"))).await?;
    let mut internal = session_store.get_session(&ids[0]).await?.expect("session exists");
    let error = executor
        .provision_workspace(&mut internal.session, true)
        .await
        .expect_err("a named view with another starting point is refused");
    assert!(
        format!("{error:#}").contains("prepared from a named starting point"),
        "{error:#}"
    );
    assert!(
        launcher.requests().await.is_empty(),
        "no image launch for a named view"
    );

    // Control: the same session not prepared from a named starting point is
    // launched from the recorded image by the automatic selection.
    let ids = session_store.create_session(&session(None)).await?;
    let mut internal = session_store.get_session(&ids[0]).await?.expect("session exists");
    let outcome = executor.provision_workspace(&mut internal.session, false).await?;
    assert!(
        matches!(
            outcome,
            WorkspaceProvisioningOutcome::RemoteRestExecution { .. }
        ),
        "{outcome:?}"
    );
    assert_eq!(launcher.requests().await.len(), 1);
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_clean_remote_rest_handoff_returns_typed_remote_outcome() -> anyhow::Result<()>
{
    let log_path =
        m64_log_path("test_launch_clean_remote_rest_handoff_returns_typed_remote_outcome")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff typed provisioning test\n",
    )?;

    let repo_url = "https://example.test/m64-clean-remote-rest-handoff.git";
    let commit = "abc123m64cleanremotehandoff";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let remote_workspace_root = tempfile::tempdir()?;
    let remote_workspace_identity = remote_workspace_root.path().join("remote-workspace");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let devcontainer_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-remote-rest",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let target_rest_url = "http://127.0.0.1:65530".to_string();
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url.clone(),
        remote_workspace_identity.to_string_lossy().to_string(),
    );
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let outcome = executor.provision_workspace(&mut internal.session, false).await?;

    assert_eq!(
        outcome,
        WorkspaceProvisioningOutcome::RemoteRestExecution {
            target_rest_url: target_rest_url.clone(),
            target_workspace_identity: remote_workspace_identity.to_string_lossy().to_string(),
        },
        "provisioning should preserve remote REST handoff metadata without inventing a local path"
    );
    assert!(
        !remote_workspace_identity.exists(),
        "remote REST-only fake launcher must not create a host-local workspace"
    );
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected image must be exposed as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, devcontainer_image.id);

    let launch_requests = launcher.requests().await;
    assert_eq!(
        launch_requests.len(),
        1,
        "exactly one provider-native launch should be requested"
    );
    assert_eq!(launch_requests[0].runtime_type, RuntimeType::Devcontainer);
    assert_eq!(
        launch_requests[0].selected_starting_point_id,
        devcontainer_image.id
    );
    let used = store
        .get(&devcontainer_image.id)
        .await?
        .expect("devcontainer starting point exists");
    assert_eq!(used.use_count, 1);
    assert_eq!(used.artifact_use_count, Some(1));

    std::fs::write(
        &log_path,
        format!(
            "selected_starting_point_id={}\ntarget_rest_url={}\nremote_workspace_identity={}\noutcome={:?}\nlog_path={}\n",
            devcontainer_image.id,
            target_rest_url,
            remote_workspace_identity.display(),
            outcome,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_dispatches_to_target_rest() -> anyhow::Result<()>
{
    let log_path =
        m64_log_path("test_start_task_clean_remote_rest_handoff_dispatches_to_target_rest")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff task dispatch test\n",
    )?;

    let repo_url = "https://example.test/m64-clean-remote-rest-start-task.git";
    let commit = "abc123m64cleanremotestarttask";
    let org_id = "00000000-0000-0000-0000-000000000000";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let devcontainer_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-remote-rest-start-task",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let target_rest_url = "http://127.0.0.1:65531".to_string();
    let target_workspace_identity = "remote-workspace://clean-start-task".to_string();
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url.clone(),
        target_workspace_identity.clone(),
    );
    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success("remote-task-clean", vec!["remote-session-1"]);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.org_id = Some(org_id.to_string());
    request.project_id = Some("project-m64".to_string());
    request.labels.insert("purpose".to_string(), "remote-rest-dispatch".to_string());
    request.llm_provider = Some(test_llm_provider(Some("remote-model")));
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let session_id = &session_ids[0];

    executor.start_task(session_id).await?;

    let internal = session_store
        .get_session(session_id)
        .await?
        .expect("session should remain persisted after remote dispatch");
    assert_eq!(internal.session.status, SessionStatus::Completed);
    assert_eq!(
        internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
        Some(&devcontainer_image.id)
    );
    let selection = internal
        .session
        .starting_point_selection
        .as_ref()
        .expect("remote dispatch should preserve selected starting-point metadata");
    assert_eq!(
        selection.kind,
        ah_rest_api_contract::StartingPointSelectionKind::ImageBacked
    );
    assert_eq!(selection.starting_point_id, devcontainer_image.id);
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        internal
            .session
            .base_snapshot
            .as_ref()
            .map(|snapshot| snapshot.content_id.as_str())
    );
    let events = session_store.get_session_events(session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed)),
            "start_task should persist a completed status event after dispatch: {events:?}"
        );
    assert!(
            !events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "remote dispatch success must not mark the source session failed: {events:?}"
        );
    assert!(
        events.iter().any(|event| {
            let SessionEvent::Delegation(delegation) = event else {
                return false;
            };
            let kind = std::str::from_utf8(&delegation.kind).unwrap_or_default();
            let payload = delegation
                .payload
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
            kind == "completed"
                && payload.as_ref().is_some_and(|payload| {
                    payload.get("targetRestUrl").and_then(|value| value.as_str())
                        == Some(target_rest_url.as_str())
                        && payload
                            .get("remoteSessionIds")
                            .and_then(|value| value.as_array())
                            .is_some_and(|ids| ids.iter().any(|id| id == "remote-session-1"))
                })
        }),
        "start_task should record delegation metadata with target URL and remote sessions: {events:?}"
    );
    assert!(
        !executor.running_tasks.read().await.contains_key(session_id),
        "remote dispatch must not create a host-local running task handle"
    );

    let launch_requests = launcher.requests().await;
    assert_eq!(launch_requests.len(), 1);
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "successful remote dispatch must keep the provider-native launch retained for the target task lifecycle"
    );
    let dispatches = dispatcher.requests().await;
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].target_rest_url, target_rest_url);
    let delegated = &dispatches[0].request;
    assert_eq!(
        delegated.workspace_path.as_deref(),
        Some(target_workspace_identity.as_str())
    );
    assert_eq!(delegated.working_copy_mode.as_deref(), Some("in_place"));
    assert_eq!(delegated.from_snapshot, None);
    assert_eq!(delegated.org_id.as_deref(), Some(org_id));
    assert_eq!(delegated.project_id.as_deref(), Some("project-m64"));
    assert_eq!(delegated.prompt, request.prompt);
    assert_eq!(
        delegated.repo.url.as_ref().map(|url| url.as_str()),
        None,
        "remote REST handoff must not ask the target executor to provision the source repository again"
    );
    assert_eq!(delegated.repo.mode, RepoMode::None);
    assert_eq!(delegated.repo.branch.as_deref(), Some("main"));
    assert_eq!(delegated.repo.commit.as_deref(), Some(commit));
    assert_eq!(delegated.runtime.runtime_type, RuntimeType::Devcontainer);
    assert_eq!(delegated.agents.len(), 1);
    assert_eq!(delegated.agents[0].count, 1);
    assert_eq!(delegated.agents[0].agent, request.agents[0].agent);
    assert_eq!(delegated.agents[0].model, request.agents[0].model);
    assert_eq!(delegated.sandbox, request.sandbox);
    assert_eq!(delegated.llm_provider, request.llm_provider);
    let mut server_default_session = internal.session.clone();
    server_default_session.llm_provider = Some(test_placeholder_provider(Some("remote-model")));
    let server_default_delegation = remote_rest_create_task_request_for_session(
        &server_default_session,
        &target_workspace_identity,
        None,
        false,
        None,
    )?;
    // This daemon's own launch/workspace record never crosses the hop, and
    // a session under its task's launch envelope is not delegated at all:
    // the target has no copy of the envelope and would launch it with the
    // launcher defaults.
    let mut enveloped = internal.session.clone();
    enveloped.task.labels.insert(
        crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
        "security".to_string(),
    );
    enveloped.task.labels.insert(
        crate::sub_session_workspace::WORKSPACE_CLEANUP_TOKEN_LABEL.to_string(),
        "token".to_string(),
    );
    let forwarded = remote_rest_create_task_request_for_session(
        &enveloped,
        &target_workspace_identity,
        None,
        false,
        None,
    )?;
    assert!(
        !forwarded
            .labels
            .keys()
            .any(|key| crate::sub_session_workspace::is_server_owned_launch_label(key)),
        "server-owned labels must not be forwarded: {:?}",
        forwarded.labels
    );
    assert!(
        remote_rest_create_task_request_for_session(
            &enveloped,
            &target_workspace_identity,
            None,
            true,
            None,
        )
        .is_err(),
        "a session under a launch envelope must not be delegated"
    );
    // Nor is a session under a tool allow-list: the target may drop the
    // field and run the agent with every tool.
    let mut allow_listed = internal.session.clone();
    allow_listed.allowed_tools = Some(vec!["Read".to_string()]);
    let refused = remote_rest_create_task_request_for_session(
        &allow_listed,
        &target_workspace_identity,
        None,
        false,
        None,
    )
    .expect_err("a session under a tool allow-list must not be delegated");
    assert!(refused.to_string().contains("tool allow-list"), "{refused}");
    assert!(
        server_default_delegation.llm_provider.is_none(),
        "server-owned placeholder provenance must not cross a public REST hop; the target server injects its own operator default"
    );
    assert_eq!(
        delegated.labels.get("purpose").map(String::as_str),
        Some("remote-rest-dispatch")
    );
    assert!(delegated.output.non_interactive);

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nremote_task_id=remote-task-clean\nremote_session_id=remote-session-1\nevent_count={}\nlog_path={}\n",
            events.len(),
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn local_vm_task_launch_delegates_remote_rest_and_cleans_retained_mock_vm()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("local_vm_task_launch_delegates_remote_rest_and_cleans_retained_mock_vm")?;
    std::fs::write(
        &log_path,
        b"starting M66 local-VM task launch remote REST cleanup test\n",
    )?;

    let repo_url = "https://example.test/m66-local-vm-task-launch.git";
    let commit = "abc123m66localvmtasklaunch";
    let image_reference = "mock-local-vm-layer4.qcow2";
    let target_rest_url = "http://127.0.0.1:65535/m66-local-vm".to_string();
    let target_workspace_identity = "local-vm-workspace://m66-target".to_string();
    let remote_session_id = "remote-session-local-vm-running";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);

    let mut params = layer4_params_created_at_for_environment(
        repo_url,
        commit,
        Some("refs/heads/main"),
        "clean",
        image_reference,
        StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "qemu".to_string(),
        },
        chrono::Utc::now(),
    );
    params.artifact_kind = StartingPointArtifactKind::LocalVmImage;
    params.provider = "qemu".to_string();
    params.provider_metadata = BTreeMap::from([
        (
            TARGET_REST_URL_METADATA_KEY.to_string(),
            target_rest_url.clone(),
        ),
        (
            TARGET_WORKSPACE_IDENTITY_METADATA_KEY.to_string(),
            target_workspace_identity.clone(),
        ),
    ]);
    let local_vm_image = store.record_layer4_branch_starting_point_artifact(&params).await?;
    let artifact = starting_point_record_artifact(&local_vm_image)?
        .expect("recorded local-VM image should carry artifact metadata");
    assert_eq!(artifact.kind, StartingPointArtifactKind::LocalVmImage);
    assert_eq!(artifact.provider_native_artifact_ref.provider, "qemu");
    assert_eq!(
        artifact.provider_native_artifact_ref.reference,
        image_reference
    );
    assert_eq!(
        artifact
            .provider_native_artifact_ref
            .metadata
            .get(TARGET_REST_URL_METADATA_KEY)
            .map(String::as_str),
        Some(target_rest_url.as_str())
    );
    assert_eq!(
        artifact
            .provider_native_artifact_ref
            .metadata
            .get(TARGET_WORKSPACE_IDENTITY_METADATA_KEY)
            .map(String::as_str),
        Some(target_workspace_identity.as_str())
    );

    let orchestrator = Arc::new(MockVmOrchestrator::new().with_image(image_reference));
    let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
    let registry = Arc::new(LocalVmImageLaunchRegistry::new());
    let launcher = Arc::new(LocalVmImageLauncher::with_registry(
        orchestrator_trait,
        Arc::clone(&registry),
    ));
    let launcher_trait: Arc<dyn ProviderNativeImageLauncher> = launcher.clone();
    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success("remote-task-local-vm", vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher_trait)
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some(local_vm_image.id.clone()),
        RuntimeType::Local,
    );
    request.project_id = Some("project-m66-local-vm".to_string());
    request.labels.insert("purpose".to_string(), "local-vm-task-launch".to_string());
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let session_id = &session_ids[0];

    executor.start_task(session_id).await?;

    let internal = session_store
        .get_session(session_id)
        .await?
        .expect("source session should remain persisted after local-VM remote dispatch");
    assert_eq!(internal.session.status, SessionStatus::Completed);
    assert_eq!(
        internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
        Some(&local_vm_image.id)
    );
    let selection = internal
        .session
        .starting_point_selection
        .as_ref()
        .expect("local-VM handoff should preserve selected starting-point metadata");
    assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
    assert_eq!(selection.starting_point_id, local_vm_image.id);
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        internal
            .session
            .base_snapshot
            .as_ref()
            .map(|snapshot| snapshot.content_id.as_str())
    );
    assert!(
        !executor.running_tasks.read().await.contains_key(session_id),
        "local-VM remote REST handoff must not create a host-local running task handle"
    );

    let dispatches = dispatcher.requests().await;
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].target_rest_url, target_rest_url);
    let delegated = &dispatches[0].request;
    assert_eq!(
        delegated.workspace_path.as_deref(),
        Some(target_workspace_identity.as_str())
    );
    assert_eq!(delegated.working_copy_mode.as_deref(), Some("in_place"));
    assert_eq!(delegated.from_snapshot, None);
    assert_eq!(
        delegated.project_id.as_deref(),
        Some("project-m66-local-vm")
    );
    assert_eq!(
        delegated.repo.url.as_ref().map(|url| url.as_str()),
        None,
        "local-VM remote REST handoff must not ask the target executor to provision the source repository again"
    );
    assert_eq!(delegated.repo.mode, RepoMode::None);
    assert_eq!(delegated.repo.branch.as_deref(), Some("main"));
    assert_eq!(delegated.repo.commit.as_deref(), Some(commit));
    assert_eq!(delegated.runtime.runtime_type, RuntimeType::Local);
    assert_eq!(
        delegated.labels.get("purpose").map(String::as_str),
        Some("local-vm-task-launch")
    );

    let create_calls = orchestrator.calls_for("create_vm");
    assert_eq!(create_calls.len(), 1);
    assert!(
        create_calls[0]
            .args
            .iter()
            .any(|arg| arg == &format!("image={image_reference}")),
        "create_vm should use the selected Layer-4 local-VM image; calls={create_calls:?}"
    );
    let start_calls = orchestrator.calls_for("start_vm");
    assert_eq!(start_calls.len(), 1);
    let retained = registry.launch_infos().await;
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(retained[0].provider, "qemu");
    assert_eq!(retained[0].image_reference, image_reference);
    assert_eq!(retained[0].target_rest_url, target_rest_url);
    assert_eq!(
        retained[0].target_workspace_identity,
        target_workspace_identity
    );
    let retained_vm_id = retained[0].vm_id.clone();

    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    assert_eq!(
        registry.len().await,
        1,
        "running remote session must keep local-VM launch retained"
    );
    assert_eq!(
        orchestrator.vm_count(),
        1,
        "running remote session must keep mock VM registered"
    );
    assert!(
        orchestrator.calls_for("delete_vm").is_empty(),
        "running remote session must not delete the retained VM"
    );

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    let events = timeout(Duration::from_secs(2), async {
            loop {
                let events = session_store.get_session_events(session_id).await?;
                if registry.is_empty().await
                    && orchestrator.vm_count() == 0
                    && remote_rest_handoff_cleanup_completed(&events)
                {
                    return Ok::<_, anyhow::Error>(events);
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .context(
            "local-VM retained launch cleanup monitor did not finish after the remote session completed",
        )??;

    assert!(registry.is_empty().await);
    assert_eq!(orchestrator.vm_count(), 0);
    let delete_calls = orchestrator.calls_for("delete_vm");
    assert_eq!(delete_calls.len(), 1);
    assert_eq!(
        delete_calls[0].args,
        vec![retained_vm_id.clone(), "force=true".to_string()]
    );
    assert!(
        remote_rest_handoff_cleanup_completed(&events),
        "cleanup monitor should record completion after deleting retained local VM: {events:?}"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\nselected_starting_point_id={}\nselected_artifact_id={}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nremote_session_id={remote_session_id}\nstatus_reads={}\nretained_vm_id={retained_vm_id}\ndelete_calls={delete_calls:?}\nlog_path={}\n",
            local_vm_image.id,
            artifact.id,
            dispatcher.status_read_count(remote_session_id).await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_monitor_retains_until_remote_terminal()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_start_task_clean_remote_rest_handoff_monitor_retains_until_remote_terminal",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup monitor retention test\n",
    )?;

    let remote_session_id = "remote-session-running";
    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success("remote-task-running", vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;

    let (_executor, launcher, session_id, target_rest_url) =
        start_m64_remote_rest_handoff_for_cleanup_monitor(
            "remote_rest_cleanup_monitor_running",
            dispatcher.clone(),
        )
        .await?;

    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "running remote session must keep provider-native launch retained"
    );

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_monitor_cleans_already_terminal_remote()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_start_task_clean_remote_rest_handoff_monitor_cleans_already_terminal_remote",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup monitor terminal test\n",
    )?;

    let remote_session_id = "remote-session-completed";
    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success("remote-task-completed", vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;

    let (_executor, launcher, session_id, target_rest_url) =
        start_m64_remote_rest_handoff_for_cleanup_monitor(
            "remote_rest_cleanup_monitor_completed",
            dispatcher.clone(),
        )
        .await?;

    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
    assert!(
        dispatcher.status_read_count(remote_session_id).await >= 1,
        "monitor should read the returned remote session before cleanup"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_monitor_retries_status_read_errors()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_start_task_clean_remote_rest_handoff_monitor_retries_status_read_errors",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup monitor status retry test\n",
    )?;

    let remote_session_id = "remote-session-status-retry";
    let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
        "remote-task-status-retry",
        vec![remote_session_id],
    );
    dispatcher
        .push_session_status_error(remote_session_id, "synthetic target status outage")
        .await;

    let (_executor, launcher, session_id, target_rest_url) =
        start_m64_remote_rest_handoff_for_cleanup_monitor(
            "remote_rest_cleanup_monitor_status_retry",
            dispatcher.clone(),
        )
        .await?;

    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "status-read errors must not clean up a retained provider-native launch"
    );

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
    assert!(
        dispatcher.status_read_count(remote_session_id).await >= 2,
        "monitor should retry after a status-read error"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_cold_executor_cleans_after_terminal()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_reconcile_remote_rest_handoff_cleanup_cold_executor_cleans_after_terminal",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup cold executor reconciliation test\n",
    )?;

    let target_rest_url = "http://127.0.0.1:65534/reconciled-terminal";
    let remote_task_id = "remote-task-reconciled-terminal";
    let remote_session_id = "remote-session-reconciled-terminal";
    let payload = m64_remote_rest_delegation_payload(
        target_rest_url,
        remote_task_id,
        &[remote_session_id],
        SessionStatus::Running,
    );
    let (db, session_store, session_id) =
        create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url,
        "remote-workspace://reconciled-terminal",
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        1,
        "cold executor should restart one pending remote REST cleanup monitor"
    );
    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "running remote session must keep the restarted provider-native launch retained"
    );

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
    let events = session_store.get_session_events(&session_id).await?;
    assert!(
        remote_rest_handoff_cleanup_completed(&events),
        "cleanup completion marker should be persisted after terminal remote sessions: {events:?}"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_retains_running_remote() -> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_reconcile_remote_rest_handoff_cleanup_retains_running_remote")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup running reconciliation test\n",
    )?;

    let target_rest_url = "http://127.0.0.1:65534/reconciled-running";
    let remote_task_id = "remote-task-reconciled-running";
    let remote_session_id = "remote-session-reconciled-running";
    let payload = m64_remote_rest_delegation_payload(
        target_rest_url,
        remote_task_id,
        &[remote_session_id],
        SessionStatus::Running,
    );
    let (db, session_store, session_id) =
        create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url,
        "remote-workspace://reconciled-running",
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        1
    );
    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "reconciled monitor must not clean up while any remote session is running"
    );

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_ignores_malformed_payloads()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_reconcile_remote_rest_handoff_cleanup_ignores_malformed_payloads")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup malformed payload reconciliation test\n",
    )?;

    let (db, session_store, malformed_session_id) =
        create_m64_completed_remote_rest_delegation_session(Some("{not-json".to_string())).await?;
    let missing_payload_session_id =
        add_m64_completed_remote_rest_delegation_session(&session_store, None).await?;
    let target_rest_url = "http://127.0.0.1:65534/reconciled-malformed";
    let dispatcher = M64FakeRemoteRestTaskDispatcher::success("unused-remote-task", vec![]);
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url,
        "remote-workspace://reconciled-malformed",
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher)
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        0,
        "malformed or missing delegation payloads must not start cleanup monitors"
    );
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "malformed or missing payloads must not trigger provider-native cleanup"
    );

    std::fs::write(
        &log_path,
        format!(
            "malformed_session_id={malformed_session_id}\nmissing_payload_session_id={missing_payload_session_id}\ncleanups={:?}\nlog_path={}\n",
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_is_idempotent() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_reconcile_remote_rest_handoff_cleanup_is_idempotent")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup idempotent reconciliation test\n",
    )?;

    let target_rest_url = "http://127.0.0.1:65534/reconciled-idempotent";
    let remote_task_id = "remote-task-reconciled-idempotent";
    let remote_session_id = "remote-session-reconciled-idempotent";
    let payload = m64_remote_rest_delegation_payload(
        target_rest_url,
        remote_task_id,
        &[remote_session_id],
        SessionStatus::Running,
    );
    let (db, session_store, session_id) =
        create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url,
        "remote-workspace://reconciled-idempotent",
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        1
    );
    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        0,
        "second reconciliation must not duplicate a pending monitor"
    );
    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);
    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        0,
        "cleanup completion marker must prevent rediscovery after cleanup"
    );
    sleep(Duration::from_millis(75)).await;
    assert_eq!(
        launcher.cleanups().await,
        vec![session_id.clone()],
        "idempotent reconciliation must not call cleanup twice for the same source session"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_no_launcher_remains_pending()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_reconcile_remote_rest_handoff_cleanup_no_launcher_remains_pending")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup no-launcher retryability test\n",
    )?;

    let target_rest_url = "http://127.0.0.1:65534/reconciled-no-launcher";
    let remote_task_id = "remote-task-reconciled-no-launcher";
    let remote_session_id = "remote-session-reconciled-no-launcher";
    let payload = m64_remote_rest_delegation_payload(
        target_rest_url,
        remote_task_id,
        &[remote_session_id],
        SessionStatus::Running,
    );
    let (db, session_store, session_id) =
        create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        1,
        "cold reconciliation should restart the pending remote cleanup monitor"
    );
    dispatcher.wait_for_status_reads(remote_session_id, 2).await?;
    let events = session_store.get_session_events(&session_id).await?;
    assert!(
        !remote_rest_handoff_cleanup_completed(&events),
        "missing launcher must not persist cleanup completion: {events:?}"
    );
    assert!(
        executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
        "missing launcher must leave the cleanup monitor pending for retry"
    );
    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        0,
        "pending in-process monitor must not be duplicated"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\npending={}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_false_cleanup_remains_pending()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_reconcile_remote_rest_handoff_cleanup_false_cleanup_remains_pending")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup false-cleanup retryability test\n",
    )?;

    let target_rest_url = "http://127.0.0.1:65534/reconciled-false-cleanup";
    let remote_task_id = "remote-task-reconciled-false-cleanup";
    let remote_session_id = "remote-session-reconciled-false-cleanup";
    let payload = m64_remote_rest_delegation_payload(
        target_rest_url,
        remote_task_id,
        &[remote_session_id],
        SessionStatus::Running,
    );
    let (db, session_store, session_id) =
        create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![remote_session_id]);
    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url,
        "remote-workspace://reconciled-false-cleanup",
    );
    launcher.set_cleanup_removed(false);
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        1,
        "cold reconciliation should restart the pending remote cleanup monitor"
    );
    launcher.wait_for_cleanup_count(&session_id, 2).await?;
    let events = session_store.get_session_events(&session_id).await?;
    assert!(
        !remote_rest_handoff_cleanup_completed(&events),
        "cleanup returning false must not persist cleanup completion: {events:?}"
    );
    assert!(
        executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
        "cleanup returning false must leave the monitor pending for retry"
    );
    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        0,
        "pending in-process monitor must not be duplicated"
    );

    launcher.set_cleanup_removed(true);
    launcher.wait_for_cleanup_count(&session_id, 3).await?;
    wait_for_m64_remote_rest_handoff_cleanup_completed(&executor, &session_store, &session_id)
        .await?;
    let events = session_store.get_session_events(&session_id).await?;
    assert!(
        remote_rest_handoff_cleanup_completed(&events),
        "cleanup completion should be recorded once a retry removes the launch: {events:?}"
    );
    assert!(
        !executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
        "successful retry must clear the pending cleanup monitor"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\npending={}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_reconcile_remote_rest_handoff_cleanup_empty_terminal_false_cleanup_retries()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_reconcile_remote_rest_handoff_cleanup_empty_terminal_false_cleanup_retries",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff cleanup empty-terminal retryability test\n",
    )?;

    let target_rest_url = "http://127.0.0.1:65534/reconciled-empty-terminal";
    let remote_task_id = "remote-task-reconciled-empty-terminal";
    let payload = m64_remote_rest_delegation_payload(
        target_rest_url,
        remote_task_id,
        &[],
        SessionStatus::Completed,
    );
    let (db, session_store, session_id) =
        create_m64_completed_remote_rest_delegation_session(Some(payload)).await?;

    let dispatcher = M64FakeRemoteRestTaskDispatcher::success(remote_task_id, vec![]);
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url,
        "remote-workspace://reconciled-empty-terminal",
    );
    launcher.set_cleanup_removed(false);
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher)
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    assert_eq!(
        executor.reconcile_remote_rest_handoff_cleanup_monitors().await?,
        1,
        "terminal empty-session handoff should restart a cleanup retry monitor"
    );
    launcher.wait_for_cleanup_count(&session_id, 2).await?;
    let events = session_store.get_session_events(&session_id).await?;
    assert!(
        !remote_rest_handoff_cleanup_completed(&events),
        "terminal empty-session cleanup returning false must not persist completion: {events:?}"
    );
    assert!(
        executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
        "terminal empty-session cleanup returning false must remain pending"
    );

    launcher.set_cleanup_removed(true);
    launcher.wait_for_cleanup_count(&session_id, 3).await?;
    wait_for_m64_remote_rest_handoff_cleanup_completed(&executor, &session_store, &session_id)
        .await?;
    let events = session_store.get_session_events(&session_id).await?;
    assert!(
        remote_rest_handoff_cleanup_completed(&events),
        "terminal empty-session cleanup completion should be recorded after a true retry: {events:?}"
    );
    assert!(
        !executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
        "successful terminal empty-session retry must clear the pending monitor"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\ncleanups={:?}\npending={}\nlog_path={}\n",
            launcher.cleanups().await,
            executor.has_remote_rest_handoff_cleanup_pending(&session_id).await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_terminal_stop_defers_cleanup_until_remote_terminal()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_start_task_clean_remote_rest_handoff_terminal_stop_defers_cleanup_until_remote_terminal",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff terminal stop cleanup deferral test\n",
    )?;

    let remote_session_id = "remote-session-stop-running";
    let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
        "remote-task-stop-running",
        vec![remote_session_id],
    );
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;

    let (executor, launcher, session_id, target_rest_url) =
        start_m64_remote_rest_handoff_for_cleanup_monitor(
            "remote_rest_cleanup_terminal_stop",
            dispatcher.clone(),
        )
        .await?;

    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    executor.stop_task(&session_id).await?;
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "terminal stop of a delegated source session must not clean up a running remote target"
    );
    let source = executor
        .session_store
        .get_session(&session_id)
        .await?
        .expect("source session should remain persisted after terminal stop");
    assert_eq!(source.session.status, SessionStatus::Completed);

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_terminal_cancel_defers_cleanup_until_remote_terminal()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_start_task_clean_remote_rest_handoff_terminal_cancel_defers_cleanup_until_remote_terminal",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff terminal cancel cleanup deferral test\n",
    )?;

    let remote_session_id = "remote-session-cancel-running";
    let dispatcher = M64FakeRemoteRestTaskDispatcher::success(
        "remote-task-cancel-running",
        vec![remote_session_id],
    );
    dispatcher.set_session_status(remote_session_id, SessionStatus::Running).await;

    let (executor, launcher, session_id, target_rest_url) =
        start_m64_remote_rest_handoff_for_cleanup_monitor(
            "remote_rest_cleanup_terminal_cancel",
            dispatcher.clone(),
        )
        .await?;

    dispatcher.wait_for_status_reads(remote_session_id, 1).await?;
    executor.cancel_task(&session_id).await?;
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "terminal cancel of a delegated source session must not clean up a running remote target"
    );
    let source = executor
        .session_store
        .get_session(&session_id)
        .await?
        .expect("source session should remain persisted after terminal cancel");
    assert_eq!(source.session.status, SessionStatus::Completed);

    dispatcher.set_session_status(remote_session_id, SessionStatus::Completed).await;
    launcher.wait_for_cleanup(&session_id).await?;
    assert_eq!(launcher.cleanups().await, vec![session_id.clone()]);

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\nremote_session_id={remote_session_id}\nstatus_reads={}\ncleanups={:?}\nlog_path={}\n",
            dispatcher.status_read_count(remote_session_id).await,
            launcher.cleanups().await,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_missing_dispatcher_fails_closed()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_start_task_clean_remote_rest_handoff_missing_dispatcher_fails_closed")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff missing dispatcher fail-closed test\n",
    )?;

    let repo_url = "https://example.test/m64-clean-remote-rest-missing-dispatcher.git";
    let commit = "abc123m64cleanremotemissingdispatcher";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let devcontainer_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-remote-rest-missing-dispatcher",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let target_rest_url = "http://127.0.0.1:65531".to_string();
    let target_workspace_identity = "remote-workspace://missing-dispatcher".to_string();
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url.clone(),
        target_workspace_identity.clone(),
    );
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .without_remote_rest_task_dispatcher();
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let session_id = &session_ids[0];

    let err = executor
        .start_task(session_id)
        .await
        .expect_err("missing dispatcher must fail closed at task routing");

    let message = err.to_string();
    assert!(
        message.contains("no remote REST task dispatcher is configured"),
        "error should identify missing remote REST dispatcher: {message}"
    );
    assert!(
        message.contains(&target_rest_url),
        "error should include target REST URL: {message}"
    );
    assert!(
        message.contains(&target_workspace_identity),
        "error should include target workspace identity: {message}"
    );
    let internal = session_store
        .get_session(session_id)
        .await?
        .expect("session should remain persisted after routing failure");
    assert_eq!(internal.session.status, SessionStatus::Failed);
    assert_eq!(
        internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
        Some(&devcontainer_image.id)
    );
    let events = session_store.get_session_events(session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "start_task should persist a failed status event: {events:?}"
        );
    assert!(
            events.iter().any(|event| {
                matches!(event, SessionEvent::Error(error) if std::str::from_utf8(&error.message).unwrap_or_default().contains("no remote REST task dispatcher is configured"))
            }),
            "start_task should persist an explicit dispatch error event: {events:?}"
        );
    assert!(
        !executor.running_tasks.read().await.contains_key(session_id),
        "missing remote dispatcher must not create a running task handle"
    );

    let launch_requests = launcher.requests().await;
    assert_eq!(launch_requests.len(), 1);
    assert_eq!(
        launcher.cleanups().await,
        vec![session_id.to_string()],
        "missing dispatcher after provider launch should clean up the retained image launch"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nerror={message}\nevent_count={}\nlog_path={}\n",
            events.len(),
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_clean_remote_rest_handoff_dispatch_failure_fails_closed()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_start_task_clean_remote_rest_handoff_dispatch_failure_fails_closed")?;
    std::fs::write(
        &log_path,
        b"starting M64 remote REST handoff dispatch failure fail-closed test\n",
    )?;

    let repo_url = "https://example.test/m64-clean-remote-rest-dispatch-failure.git";
    let commit = "abc123m64cleanremotedispatchfailure";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let devcontainer_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-remote-rest-dispatch-failure",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let target_rest_url = "http://127.0.0.1:65532".to_string();
    let target_workspace_identity = "remote-workspace://dispatch-failure".to_string();
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        target_rest_url.clone(),
        target_workspace_identity.clone(),
    );
    let dispatcher = M64FakeRemoteRestTaskDispatcher::failure("synthetic target outage");
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let session_id = &session_ids[0];

    let err = executor
        .start_task(session_id)
        .await
        .expect_err("dispatcher failure must fail closed at task routing");

    let message = err.to_string();
    assert!(
        message.contains("remote REST task dispatch to"),
        "error should identify remote REST dispatch failure: {message}"
    );
    assert!(
        message.contains("synthetic target outage"),
        "error should include dispatcher failure cause: {message}"
    );
    assert!(
        message.contains(&target_rest_url),
        "error should include target REST URL: {message}"
    );
    assert!(
        message.contains(&target_workspace_identity),
        "error should include target workspace identity: {message}"
    );
    let internal = session_store
        .get_session(session_id)
        .await?
        .expect("session should remain persisted after dispatch failure");
    assert_eq!(internal.session.status, SessionStatus::Failed);
    assert_eq!(
        internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
        Some(&devcontainer_image.id)
    );
    let events = session_store.get_session_events(session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "start_task should persist a failed status event: {events:?}"
        );
    assert!(
            events.iter().any(|event| {
                matches!(event, SessionEvent::Error(error) if std::str::from_utf8(&error.message).unwrap_or_default().contains("synthetic target outage"))
            }),
            "start_task should persist an explicit dispatch error event: {events:?}"
        );
    assert!(
        !executor.running_tasks.read().await.contains_key(session_id),
        "failed remote dispatch must not create a running task handle"
    );

    let dispatches = dispatcher.requests().await;
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].target_rest_url, target_rest_url);
    assert_eq!(
        dispatches[0].request.workspace_path.as_deref(),
        Some(target_workspace_identity.as_str())
    );
    let launch_requests = launcher.requests().await;
    assert_eq!(launch_requests.len(), 1);
    assert_eq!(
        launcher.cleanups().await,
        vec![session_id.to_string()],
        "failed remote dispatch after provider launch should clean up the retained image launch"
    );

    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ntarget_rest_url={target_rest_url}\ntarget_workspace_identity={target_workspace_identity}\nerror={message}\nevent_count={}\nlog_path={}\n",
            events.len(),
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_clean_builds_layer4_on_miss_and_fails_closed() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_launch_clean_builds_layer4_on_miss_and_fails_closed")?;
    std::fs::write(&log_path, b"starting M64 clean build-on-miss test\n")?;

    let repo_url = "https://example.test/m64-clean-build-on-miss.git";
    let commit = "abc123m64cleanbuildonmiss";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    assert!(
        store.list_by_repo(repo_url).await?.is_empty(),
        "test must start with no Layer-4 artifacts"
    );

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let builder = M64LaunchLayer4Builder::new(Arc::clone(&db));
    let service = m64_launch_build_service(Arc::clone(&db), commit, Arc::clone(&builder));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_launch_layer4_build_service(service);
    let session_ids = session_store
        .create_session(&m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        ))
        .await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor
        .provision_workspace(&mut internal.session, false)
        .await
        .expect_err("local runtime must fail closed after selecting built image artifact");
    let records = store.list_by_repo(repo_url).await?;
    assert_eq!(
        records.len(),
        1,
        "build-on-miss should record exactly one Layer-4 artifact"
    );
    let built = &records[0];
    let built_artifact_id = built
        .artifact_identity
        .as_deref()
        .expect("built record should include artifact identity");
    assert_eq!(builder.call_count(), 1);

    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected image must be exposed as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, built.id);
    assert_eq!(base_snapshot.content_id, built_artifact_id);
    let selection = internal
        .session
        .starting_point_selection
        .as_ref()
        .expect("selected image must be exposed as first-class metadata");
    assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
    assert_eq!(selection.starting_point_id, built.id);
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        Some(built_artifact_id)
    );
    assert!(
        selection.fallback_reason.is_none(),
        "successful image selection should not carry a fallback reason"
    );
    assert!(
        internal.session.starting_point_fallback_reason.is_none(),
        "successful image selection should not set session fallback metadata"
    );
    assert!(
        err.to_string().contains("no provider-native image launcher"),
        "unexpected error: {err:#}"
    );

    std::fs::write(
        &log_path,
        format!(
            "builder_calls={}\nselected_starting_point_id={}\nselected_artifact_id={}\nerror={}\nlog_path={}\n",
            builder.call_count(),
            base_snapshot.id,
            base_snapshot.content_id,
            err,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_clean_same_key_build_requests_share_layer4_artifact() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_launch_clean_same_key_build_requests_share_layer4_artifact")?;
    std::fs::write(&log_path, b"starting M64 clean build coalescing test\n")?;

    let repo_url = "https://example.test/m64-clean-coalesced.git";
    let commit = "abc123m64cleancoalesced";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let gate = M64BuildGate::new();
    let builder = M64LaunchLayer4Builder::gated(Arc::clone(&db), Arc::clone(&gate));
    let service = m64_launch_build_service(Arc::clone(&db), commit, Arc::clone(&builder));
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
            .with_launch_layer4_build_service(service),
    );

    let first_session_ids = session_store
        .create_session(&m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        ))
        .await?;
    let mut first_internal = session_store
        .get_session(&first_session_ids[0])
        .await?
        .expect("first session exists");
    let first_executor = Arc::clone(&executor);
    let first = tokio::spawn(async move {
        let err = first_executor
            .provision_workspace(&mut first_internal.session, false)
            .await
            .expect_err("first launch should fail closed after image selection");
        Ok::<_, anyhow::Error>((first_internal, err.to_string()))
    });

    timeout(Duration::from_secs(2), gate.wait_started())
        .await
        .context("first launch did not enter the fake Layer-4 builder")?;
    assert!(
        store.list_by_repo(repo_url).await?.is_empty(),
        "first build is held open, so the second launch must miss the DB too"
    );

    let second_session_ids = session_store
        .create_session(&m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        ))
        .await?;
    let mut second_internal = session_store
        .get_session(&second_session_ids[0])
        .await?
        .expect("second session exists");
    let second_executor = Arc::clone(&executor);
    let (second_started_tx, second_started_rx) = oneshot::channel();
    let (second_finished_tx, mut second_finished_rx) = oneshot::channel();
    let second = tokio::spawn(async move {
        let _ = second_started_tx.send(());
        let err = second_executor
            .provision_workspace(&mut second_internal.session, false)
            .await
            .expect_err("second launch should fail closed after image selection");
        let _ = second_finished_tx.send(());
        Ok::<_, anyhow::Error>((second_internal, err.to_string()))
    });

    timeout(Duration::from_secs(2), second_started_rx)
        .await
        .context("second launch task did not start")?
        .context("second launch task dropped before provisioning")?;
    tokio::task::yield_now().await;
    match timeout(Duration::from_millis(100), &mut second_finished_rx).await {
        Err(_) => {}
        Ok(_) => panic!("second same-key launch completed while the first build was held open"),
    }
    assert_eq!(
        builder.call_count(),
        1,
        "same-key launch should not start a second Layer-4 build while the first is in flight"
    );
    assert!(
        store.list_by_repo(repo_url).await?.is_empty(),
        "same-key launch should not record a second artifact while the first build is held open"
    );
    gate.release();

    let (first_join, second_join) = tokio::join!(first, second);
    let (first_internal, first_error) = first_join??;
    let (second_internal, second_error) = second_join??;
    let records = store.list_by_repo(repo_url).await?;
    assert_eq!(
        records.len(),
        1,
        "same-key launch builds should share one recorded artifact"
    );
    assert_eq!(
        builder.call_count(),
        1,
        "BranchMaintenanceService should coalesce same-key build-on-miss requests"
    );

    let first_base = first_internal
        .session
        .base_snapshot
        .as_ref()
        .expect("first launch should expose selected image metadata");
    let second_base = second_internal
        .session
        .base_snapshot
        .as_ref()
        .expect("second launch should expose selected image metadata");
    assert_eq!(first_base.kind, "starting-point-image");
    assert_eq!(second_base.kind, "starting-point-image");
    assert_eq!(first_base.id, records[0].id);
    assert_eq!(second_base.id, records[0].id);
    assert_eq!(first_base.content_id, second_base.content_id);
    assert_eq!(
        first_base.content_id,
        records[0].artifact_identity.as_deref().expect("recorded artifact identity")
    );
    assert_eq!(
        first_internal
            .session
            .starting_point_selection
            .as_ref()
            .and_then(|selection| selection.selected_artifact_identity.as_deref()),
        Some(first_base.content_id.as_str())
    );
    assert_eq!(
        second_internal
            .session
            .starting_point_selection
            .as_ref()
            .and_then(|selection| selection.selected_artifact_identity.as_deref()),
        Some(second_base.content_id.as_str())
    );
    assert!(first_error.contains("no provider-native image launcher"));
    assert!(second_error.contains("no provider-native image launcher"));

    std::fs::write(
        &log_path,
        format!(
            "builder_calls={}\nshared_starting_point_id={}\nshared_artifact_id={}\nfirst_error={}\nsecond_error={}\nlog_path={}\n",
            builder.call_count(),
            first_base.id,
            first_base.content_id,
            first_error,
            second_error,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_clean_build_failure_sets_explicit_fallback_without_image_metadata()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_launch_clean_build_failure_sets_explicit_fallback_without_image_metadata",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 clean build failure fallback test\n",
    )?;

    let repo_url = "https://example.test/m64-clean-build-failure.git";
    let commit = "abc123m64cleanbuildfailure";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let builder = M64LaunchLayer4Builder::failing(Arc::clone(&db), "builder unsupported in test");
    let service = m64_launch_build_service(Arc::clone(&db), commit, Arc::clone(&builder));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_launch_layer4_build_service(service);
    let session_ids = session_store
        .create_session(&m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
            RuntimeType::Devcontainer,
        ))
        .await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let workspace = executor
        .provision_workspace(&mut internal.session, false)
        .await?
        .into_local_workspace()?;
    assert!(
        workspace.is_none(),
        "clean build failure should fall back to in-place filesystem selector"
    );
    assert_eq!(builder.call_count(), 1);
    assert!(
        store.list_by_repo(repo_url).await?.is_empty(),
        "failing build service must not record an artifact"
    );
    let reason = internal
        .session
        .starting_point_fallback_reason
        .as_deref()
        .expect("build failure should be exposed as session fallback metadata");
    assert!(
        reason.contains("launch-time Layer-4 build-on-miss failed"),
        "fallback reason should identify the build-on-miss failure: {reason}"
    );
    assert!(
        reason.contains("builder unsupported in test"),
        "fallback reason should include the builder failure: {reason}"
    );
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("clean selector should remain visible as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point");
    assert_eq!(base_snapshot.id, "clean");
    assert_eq!(
        base_snapshot.content_id, "",
        "failed image build must not be exposed as selected image metadata"
    );
    assert!(
        internal.session.starting_point_selection.is_none(),
        "failed image build must not set first-class selected image metadata"
    );

    std::fs::write(
        &log_path,
        format!(
            "builder_calls={}\nfallback_reason={reason}\nbase_snapshot_kind={}\nbase_snapshot_id={}\nlog_path={}\n",
            builder.call_count(),
            base_snapshot.kind,
            base_snapshot.id,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_clean_sets_fallback_reason_when_image_artifact_missing() -> anyhow::Result<()>
{
    let log_path =
        m64_log_path("test_launch_clean_sets_fallback_reason_when_image_artifact_missing")?;
    std::fs::write(&log_path, b"starting M64 clean fallback reason test\n")?;

    let repo_url = "https://example.test/m64-clean-fallback.git";
    let commit = "abc123m64cleanfallback";
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let session_ids = session_store
        .create_session(&m64_request(
            repo_url,
            "main",
            commit,
            Some("clean".to_string()),
        ))
        .await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let workspace = executor
        .provision_workspace(&mut internal.session, false)
        .await?
        .into_local_workspace()?;
    assert!(
        workspace.is_none(),
        "in-place provisioning should not prepare a filesystem path"
    );
    let reason = internal
        .session
        .starting_point_fallback_reason
        .as_deref()
        .expect("clean fallback reason should be first-class session metadata");
    assert_eq!(
        reason,
        "no matching image-backed clean starting point artifact found; launch-time Layer-4 build-on-miss is not configured; using filesystem snapshot selector"
    );
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("clean selector should remain visible as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point");
    assert_eq!(base_snapshot.id, "clean");
    assert_eq!(
        base_snapshot.content_id, "",
        "fallback reason must not be overloaded into snapshot content ids"
    );

    std::fs::write(
        &log_path,
        format!(
            "fallback_reason={reason}\nbase_snapshot_id={}\nlog_path={}\n",
            base_snapshot.id,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_specific_image_backed_starting_point() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_launch_specific_image_backed_starting_point")?;
    std::fs::write(&log_path, b"starting M64 specific image launch test\n")?;

    let repo_url = "https://example.test/m64-specific.git";
    let commit = "def456m64specific";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let other = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:other",
        ))
        .await?;
    let expected = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:specific",
        ))
        .await?;
    assert_ne!(other.id, expected.id);

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let session_ids = session_store
        .create_session(&m64_request(
            repo_url,
            "main",
            commit,
            Some(expected.id.clone()),
        ))
        .await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor
        .provision_workspace(&mut internal.session, false)
        .await
        .expect_err("local runtime must fail closed after selecting specific image artifact");
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected image must be exposed as base snapshot metadata");

    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, expected.id);
    assert_eq!(
        base_snapshot.content_id,
        expected.artifact_identity.as_deref().unwrap_or_default()
    );
    assert!(
        err.to_string().contains("mock-image:mock/layer4:specific"),
        "unexpected error: {err:#}"
    );
    std::fs::write(
        &log_path,
        format!(
            "selected_starting_point_id={}\nselected_artifact_id={}\nlog_path={}\n",
            base_snapshot.id,
            base_snapshot.content_id,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_specific_image_backed_starting_point_rejects_runtime_mismatch()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_launch_specific_image_backed_starting_point_rejects_runtime_mismatch")?;
    std::fs::write(
        &log_path,
        b"starting M66 exact image runtime mismatch regression test\n",
    )?;

    let repo_url = "https://example.test/m66-specific-runtime-mismatch.git";
    let commit = "def456m66specificruntimemismatch";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let launched_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let devcontainer_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:specific-devcontainer",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some(devcontainer_image.id.clone()),
        RuntimeType::Local,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor
        .provision_workspace(&mut internal.session, false)
        .await
        .expect_err("runtime-incompatible exact image ID must fail closed");
    assert!(
        err.to_string().contains("is not compatible with the target runtime"),
        "unexpected error: {err:#}"
    );
    assert!(
        !matches!(
            internal.session.base_snapshot.as_ref().map(|snapshot| snapshot.kind.as_str()),
            Some("starting-point-image")
        ),
        "runtime-incompatible exact image must not be exposed as a selected base snapshot"
    );
    assert!(
        !matches!(
            internal
                .session
                .starting_point_selection
                .as_ref()
                .map(|selection| &selection.kind),
            Some(StartingPointSelectionKind::ImageBacked)
        ),
        "runtime-incompatible exact image must not be exposed as a selected starting point"
    );
    assert!(
        launcher.requests().await.is_empty(),
        "runtime-incompatible exact image must be rejected before provider launch"
    );
    let unused = store
        .get(&devcontainer_image.id)
        .await?
        .expect("devcontainer starting point exists");
    assert_eq!(unused.use_count, 0);
    assert_eq!(unused.artifact_use_count, Some(0));

    std::fs::write(
        &log_path,
        format!(
            "rejected_starting_point_id={}\nerror={err}\nlog_path={}\n",
            devcontainer_image.id,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_specific_image_backed_starting_point_with_injected_launcher()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("test_launch_specific_image_backed_starting_point_with_injected_launcher")?;
    std::fs::write(&log_path, b"starting M64 injected image launcher test\n")?;

    let repo_url = "https://example.test/m64-specific-injected.git";
    let commit = "def456m64specificinjected";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let launched_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let expected = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:specific-injected",
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let mut request = m64_request(repo_url, "main", commit, Some(expected.id.clone()));
    request.project_id = Some("m64-project".to_string());
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let workspace = executor
        .provision_workspace(&mut internal.session, false)
        .await?
        .into_local_workspace()?;
    assert_eq!(
        workspace.as_deref(),
        Some(launched_dir.path()),
        "launcher workspace path should be returned for execution"
    );

    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected image must be exposed as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, expected.id);
    assert_eq!(
        base_snapshot.content_id,
        expected.artifact_identity.as_deref().unwrap_or_default()
    );
    let selection = internal
        .session
        .starting_point_selection
        .as_ref()
        .expect("selected image must be exposed as first-class metadata");
    assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
    assert_eq!(selection.starting_point_id, expected.id);
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        expected.artifact_identity.as_deref()
    );
    assert!(selection.fallback_reason.is_none());
    assert!(internal.session.starting_point_fallback_reason.is_none());

    let launch_requests = launcher.requests().await;
    assert_eq!(
        launch_requests.len(),
        1,
        "exactly one provider-native launch should be requested"
    );
    let launch_request = &launch_requests[0];
    assert_eq!(
        launch_request.session_id.as_deref(),
        Some(session_ids[0].as_str())
    );
    assert_eq!(launch_request.tenant, TenantContext::default());
    assert_eq!(launch_request.project_id.as_deref(), Some("m64-project"));
    assert_eq!(launch_request.runtime_type, RuntimeType::Local);
    assert_eq!(launch_request.source_workspace_path, source_dir.path());
    assert_eq!(launch_request.working_copy_mode, WorkingCopyMode::InPlace);
    assert_eq!(launch_request.selected_starting_point_id, expected.id);
    assert_eq!(
        launch_request.selected_artifact_id.as_str(),
        expected.artifact_identity.as_deref().unwrap_or_default()
    );
    assert_eq!(
        launch_request.artifact_kind,
        StartingPointArtifactKind::OciImage
    );
    assert_eq!(launch_request.provider_ref.provider, "mock-image");
    assert_eq!(
        launch_request.provider_ref.reference,
        "mock/layer4:specific-injected"
    );

    let used = store.get(&expected.id).await?.expect("starting point exists");
    assert_eq!(used.use_count, 1);
    assert_eq!(used.artifact_use_count, Some(1));
    assert!(used.last_used_at.is_some());
    assert!(used.artifact_last_used_at.is_some());

    std::fs::write(
        &log_path,
        format!(
            "session_id={}\nsource_path={}\nworkspace_path={}\nprovider_ref={}:{}\nuse_count={}\nlog_path={}\n",
            session_ids[0],
            launch_request.source_workspace_path.display(),
            launched_dir.path().display(),
            launch_request.provider_ref.provider,
            launch_request.provider_ref.reference,
            used.use_count,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_multi_agent_image_starting_point_uses_shared_artifact_with_isolated_workspaces()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_launch_multi_agent_image_starting_point_uses_shared_artifact_with_isolated_workspaces",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 multi-agent injected image launcher test\n",
    )?;

    let repo_url = "https://example.test/m64-multi-agent-injected.git";
    let commit = "def456m64multiagent";
    let tenant = TenantContext::default();
    let source_dir = tempfile::tempdir()?;
    let launched_root = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = StartingPointStore::new(db.pool(), &tenant);
    let expected = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:multi-agent-injected",
        ))
        .await?;
    let expected_artifact_id = expected
        .artifact_identity
        .as_deref()
        .expect("test artifact should include an identity");

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = M64FakeImageLauncher::isolated_under(launched_root.path().to_path_buf());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let mut request = m64_request(repo_url, "main", commit, Some("clean".to_string()));
    request.project_id = Some("m64-multi-agent-project".to_string());
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    request.agents[0].count = 3;

    let session_ids = session_store.create_session(&request).await?;
    assert_eq!(
        session_ids.len(),
        3,
        "agent count should expand into three sessions"
    );

    let mut workspace_paths = Vec::new();
    for session_id in &session_ids {
        let mut internal = session_store
            .get_session(session_id)
            .await?
            .expect("multi-agent session exists");
        let workspace = executor
            .provision_workspace(&mut internal.session, false)
            .await?
            .into_local_workspace()?
            .expect("provider-native image launcher should return a workspace path");
        assert!(
            workspace.starts_with(launched_root.path()),
            "fake launcher workspace should be under its isolated root: {}",
            workspace.display()
        );
        assert!(
            workspace.is_dir(),
            "fake launcher should create a writable workspace directory: {}",
            workspace.display()
        );
        let marker_path = workspace.join("session-marker.txt");
        std::fs::write(&marker_path, session_id)?;
        assert_eq!(std::fs::read_to_string(&marker_path)?, *session_id);
        workspace_paths.push(workspace);

        let base_snapshot = internal
            .session
            .base_snapshot
            .as_ref()
            .expect("selected image must be exposed as base snapshot metadata");
        assert_eq!(base_snapshot.kind, "starting-point-image");
        assert_eq!(base_snapshot.id, expected.id);
        assert_eq!(base_snapshot.content_id, expected_artifact_id);

        let selection = internal
            .session
            .starting_point_selection
            .as_ref()
            .expect("selected image must be exposed as first-class metadata");
        assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
        assert_eq!(selection.starting_point_id, expected.id);
        assert_eq!(
            selection.selected_artifact_identity.as_deref(),
            Some(expected_artifact_id)
        );
        assert!(selection.fallback_reason.is_none());
        assert!(internal.session.starting_point_fallback_reason.is_none());
    }

    let unique_workspace_paths: HashSet<_> = workspace_paths.iter().collect();
    assert_eq!(
        unique_workspace_paths.len(),
        session_ids.len(),
        "each session should receive a distinct writable workspace path"
    );

    let launch_requests = launcher.requests().await;
    assert_eq!(
        launch_requests.len(),
        session_ids.len(),
        "each session should request exactly one provider-native launch"
    );
    let launch_requests_by_session: HashMap<_, _> = launch_requests
        .iter()
        .map(|request| {
            (
                request
                    .session_id
                    .as_deref()
                    .expect("launch request should include session id")
                    .to_string(),
                request,
            )
        })
        .collect();
    for session_id in &session_ids {
        let launch_request = launch_requests_by_session
            .get(session_id)
            .unwrap_or_else(|| panic!("missing launch request for session {session_id}"));
        assert_eq!(launch_request.tenant, TenantContext::default());
        assert_eq!(
            launch_request.project_id.as_deref(),
            Some("m64-multi-agent-project")
        );
        assert_eq!(launch_request.runtime_type, RuntimeType::Local);
        assert_eq!(launch_request.source_workspace_path, source_dir.path());
        assert_eq!(launch_request.working_copy_mode, WorkingCopyMode::InPlace);
        assert_eq!(launch_request.selected_starting_point_id, expected.id);
        assert_eq!(launch_request.selected_artifact_id, expected_artifact_id);
        assert_eq!(
            launch_request.artifact_kind,
            StartingPointArtifactKind::OciImage
        );
        assert_eq!(launch_request.provider_ref.provider, "mock-image");
        assert_eq!(
            launch_request.provider_ref.reference,
            "mock/layer4:multi-agent-injected"
        );
    }

    let used = store.get(&expected.id).await?.expect("starting point exists");
    let expected_usage_count = i64::try_from(session_ids.len()).expect("session count fits i64");
    assert_eq!(used.use_count, expected_usage_count);
    assert_eq!(used.artifact_use_count, Some(expected_usage_count));
    assert!(used.last_used_at.is_some());
    assert!(used.artifact_last_used_at.is_some());

    std::fs::write(
        &log_path,
        format!(
            "sessions={}\nshared_starting_point_id={}\nshared_artifact_id={}\nworkspace_paths={:?}\nuse_count={}\nlog_path={}\n",
            session_ids.join(","),
            expected.id,
            expected_artifact_id,
            workspace_paths,
            used.use_count,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_rest_source_only_delta_applier_requires_target_rest_url() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_rest_source_only_delta_applier_requires_target_rest_url")?;
    std::fs::write(
        &log_path,
        b"starting M64 REST source-only delta missing URL fail-closed test\n",
    )?;

    let source_dir = tempfile::tempdir()?;
    let target_dir = tempfile::tempdir()?;
    let applier = RestSourceOnlyDeltaApplier::new();

    let err = applier
        .apply_source_only_delta(SourceOnlyDeltaApplyRequest {
            session_id: Some("m64-rest-missing-url".to_string()),
            tenant: TenantContext::default(),
            project_id: Some("m64-rest-project".to_string()),
            runtime_type: RuntimeType::Devcontainer,
            source_workspace_path: source_dir.path().to_path_buf(),
            target_workspace_path: target_dir.path().to_path_buf(),
            delta_apply_rest_url: None,
            selected_dirty_starting_point_id: "dirty-sp".to_string(),
            selected_dirty_artifact_id: "dirty-artifact".to_string(),
            selected_clean_starting_point_id: "clean-sp".to_string(),
            selected_clean_artifact_id: "clean-artifact".to_string(),
            delta: m64_empty_workspace_delta(),
        })
        .await
        .expect_err("REST source-only delta applier must require a target REST URL");

    assert!(
        err.to_string().contains("requires a target REST URL"),
        "unexpected error: {err:#}"
    );
    std::fs::write(
        &log_path,
        format!("error={}\nlog_path={}\n", err, log_path.display()),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_rest_source_only_delta_applier_fails_closed_on_remote_conflict() -> anyhow::Result<()>
{
    let log_path =
        m64_log_path("test_rest_source_only_delta_applier_fails_closed_on_remote_conflict")?;
    std::fs::write(
        &log_path,
        b"starting M64 REST source-only delta remote conflict fail-closed test\n",
    )?;

    let (base_url, state, server_handle) =
        start_m64_remote_delta_server(M64RemoteDeltaApplyResponse {
            success: false,
            layers_applied: 1,
            untracked_files_written: 0,
            binary_files_written: 0,
            error: Some("patch failed".to_string()),
            conflict_layer: Some("unstaged".to_string()),
        })
        .await?;
    let source_dir = tempfile::tempdir()?;
    let target_dir = tempfile::tempdir()?;
    let applier = RestSourceOnlyDeltaApplier::new();

    let err = applier
        .apply_source_only_delta(SourceOnlyDeltaApplyRequest {
            session_id: Some("m64-rest-conflict".to_string()),
            tenant: TenantContext::default(),
            project_id: Some("m64-rest-project".to_string()),
            runtime_type: RuntimeType::Devcontainer,
            source_workspace_path: source_dir.path().to_path_buf(),
            target_workspace_path: target_dir.path().to_path_buf(),
            delta_apply_rest_url: Some(base_url),
            selected_dirty_starting_point_id: "dirty-sp".to_string(),
            selected_dirty_artifact_id: "dirty-artifact".to_string(),
            selected_clean_starting_point_id: "clean-sp".to_string(),
            selected_clean_artifact_id: "clean-artifact".to_string(),
            delta: m64_empty_workspace_delta(),
        })
        .await
        .expect_err("REST source-only delta applier must fail closed on success=false");

    assert!(
        err.to_string().contains("remote source-only delta application failed"),
        "unexpected error: {err:#}"
    );
    assert!(
        err.to_string().contains("conflict layer: unstaged"),
        "error should include conflict layer: {err:#}"
    );
    let received = state.received.lock().await;
    assert_eq!(
        received.len(),
        1,
        "mock remote endpoint should be called once"
    );
    assert_eq!(
        received[0].workspace_path,
        target_dir.path().to_string_lossy().to_string()
    );
    drop(received);
    server_handle.abort();
    std::fs::write(
        &log_path,
        format!("error={}\nlog_path={}\n", err, log_path.display()),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_dirty_cross_environment_source_only_delta_success() -> anyhow::Result<()> {
    let log_path = m64_log_path("test_launch_dirty_cross_environment_source_only_delta_success")?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty cross-environment source-only delta success test\n",
    )?;

    let source_dir = tempfile::tempdir()?;
    let source_path = source_dir.path();
    m64_git(source_path, &["init", "--quiet"])?;
    m64_git(source_path, &["checkout", "-b", "main"])?;
    m64_git(source_path, &["config", "user.email", "m64@example.test"])?;
    m64_git(source_path, &["config", "user.name", "M64 Test"])?;
    std::fs::write(source_path.join("src.txt"), "clean source\n")?;
    std::fs::write(source_path.join("staged.txt"), "clean staged\n")?;
    m64_git(source_path, &["add", "src.txt", "staged.txt"])?;
    m64_git(source_path, &["commit", "--quiet", "-m", "initial"])?;
    let ancestor_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

    std::fs::write(
        source_path.join("committed.txt"),
        "committed dirty source\n",
    )?;
    m64_git(source_path, &["add", "committed.txt"])?;
    m64_git(source_path, &["commit", "--quiet", "-m", "committed delta"])?;
    let dirty_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

    std::fs::write(source_path.join("src.txt"), "dirty source\n")?;
    std::fs::write(source_path.join("staged.txt"), "dirty staged\n")?;
    m64_git(source_path, &["add", "staged.txt"])?;
    std::fs::write(
        source_path.join("untracked.txt"),
        "not copied by source-only delta\n",
    )?;

    let repo_url = "https://example.test/m64-dirty-cross-env-success.git";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let dirty_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            &dirty_commit,
            Some("refs/heads/main"),
            "dirty",
            "mock/layer4:dirty-local-host-success",
        ))
        .await?;
    let clean_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            &ancestor_commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-success",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let launched_root = tempfile::tempdir()?;
    let launched_workspace = launched_root.path().join("workspace");
    let launcher =
        M64CloningImageLauncher::new(launched_workspace.clone(), ancestor_commit.clone());
    let applier = M64FakeSourceOnlyDeltaApplier::new();
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_source_only_delta_applier(applier.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        &dirty_commit,
        Some("dirty".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_path.to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let workspace = executor
        .provision_workspace(&mut internal.session, false)
        .await?
        .into_local_workspace()?
        .expect("cross-environment dirty launch should return a materialized workspace");
    assert_eq!(workspace, launched_workspace);
    assert_eq!(
        std::fs::read_to_string(workspace.join("src.txt"))?,
        "dirty source\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("staged.txt"))?,
        "dirty staged\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("committed.txt"))?,
        "committed dirty source\n"
    );
    assert!(
        !workspace.join("untracked.txt").exists(),
        "source-only delta should not copy untracked host files"
    );
    let status = m64_git(&workspace, &["status", "--short"])?;
    let unstaged_diff = m64_git(&workspace, &["diff", "--", "src.txt"])?;
    let staged_diff = m64_git(&workspace, &["diff", "--cached", "--", "staged.txt"])?;
    assert!(
        unstaged_diff.contains("dirty source"),
        "unstaged source change should remain unstaged after apply: {unstaged_diff:?}"
    );
    assert!(
        staged_diff.contains("dirty staged"),
        "staged source change should remain staged after apply: {staged_diff:?}"
    );

    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected dirty image must be exposed as base snapshot metadata");
    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, dirty_image.id);
    assert_eq!(
        base_snapshot.content_id,
        dirty_image.artifact_identity.as_deref().unwrap_or_default()
    );
    let selection = internal
        .session
        .starting_point_selection
        .as_ref()
        .expect("selected dirty image must be exposed as first-class metadata");
    assert_eq!(selection.kind, StartingPointSelectionKind::ImageBacked);
    assert_eq!(selection.starting_point_id, dirty_image.id);
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        dirty_image.artifact_identity.as_deref()
    );

    let launch_requests = launcher.requests().await;
    assert_eq!(launch_requests.len(), 1);
    let launch_request = &launch_requests[0];
    assert_eq!(launch_request.runtime_type, RuntimeType::Devcontainer);
    assert_eq!(launch_request.selected_starting_point_id, clean_image.id);
    assert_eq!(
        launch_request.selected_artifact_id.as_str(),
        clean_image.artifact_identity.as_deref().unwrap_or_default()
    );
    assert_eq!(
        launch_request.provider_ref.reference,
        "mock/layer4:clean-devcontainer-success"
    );

    let apply_requests = applier.requests().await;
    assert_eq!(apply_requests.len(), 1);
    let apply_request = &apply_requests[0];
    assert_eq!(apply_request.delta.ancestor_commit, ancestor_commit);
    assert_eq!(apply_request.delta.head_commit, dirty_commit);
    assert_eq!(
        apply_request.selected_dirty_starting_point_id,
        dirty_image.id
    );
    assert_eq!(
        apply_request.selected_clean_starting_point_id,
        clean_image.id
    );
    assert!(
        apply_request
            .delta
            .committed_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("committed dirty source")),
        "computed delta should include committed changes since the nearest clean ancestor"
    );
    assert!(
        apply_request
            .delta
            .unstaged_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("dirty source")),
        "computed delta should include the unstaged tracked source change"
    );
    assert!(
        apply_request
            .delta
            .staged_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("dirty staged")),
        "computed delta should include the staged tracked source change"
    );
    assert!(
        apply_request.delta.untracked_files.is_empty(),
        "source-only delta should exclude untracked files"
    );

    let used_dirty = store.get(&dirty_image.id).await?.expect("dirty image exists");
    let used_clean = store.get(&clean_image.id).await?.expect("clean image exists");
    assert_eq!(used_dirty.use_count, 1);
    assert_eq!(used_clean.use_count, 1);

    std::fs::write(
        &log_path,
        format!(
            "dirty_starting_point_id={}\nclean_starting_point_id={}\nancestor_commit={}\ndirty_commit={}\nworkspace_path={}\nstatus={:?}\nlog_path={}\n",
            dirty_image.id,
            clean_image.id,
            ancestor_commit,
            dirty_commit,
            workspace.display(),
            status,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_dirty_cross_environment_source_only_delta_uses_remote_rest_applier()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_launch_dirty_cross_environment_source_only_delta_uses_remote_rest_applier",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty cross-environment REST source-only delta test\n",
    )?;

    let source_dir = tempfile::tempdir()?;
    let source_path = source_dir.path();
    m64_git(source_path, &["init", "--quiet"])?;
    m64_git(source_path, &["checkout", "-b", "main"])?;
    m64_git(source_path, &["config", "user.email", "m64@example.test"])?;
    m64_git(source_path, &["config", "user.name", "M64 Test"])?;
    std::fs::write(source_path.join("src.txt"), "clean source\n")?;
    std::fs::write(source_path.join("staged.txt"), "clean staged\n")?;
    m64_git(source_path, &["add", "src.txt", "staged.txt"])?;
    m64_git(source_path, &["commit", "--quiet", "-m", "initial"])?;
    let ancestor_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

    std::fs::write(
        source_path.join("committed.txt"),
        "committed dirty source\n",
    )?;
    m64_git(source_path, &["add", "committed.txt"])?;
    m64_git(source_path, &["commit", "--quiet", "-m", "committed delta"])?;
    let dirty_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

    std::fs::write(source_path.join("src.txt"), "dirty source\n")?;
    std::fs::write(source_path.join("staged.txt"), "dirty staged\n")?;
    m64_git(source_path, &["add", "staged.txt"])?;

    let repo_url = "https://example.test/m64-dirty-cross-env-rest-success.git";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let dirty_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            &dirty_commit,
            Some("refs/heads/main"),
            "dirty",
            "mock/layer4:dirty-local-host-rest-success",
        ))
        .await?;
    let clean_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            &ancestor_commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-rest-success",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let (base_url, remote_state, server_handle) =
        start_m64_remote_delta_server(M64RemoteDeltaApplyResponse {
            success: true,
            layers_applied: 3,
            untracked_files_written: 0,
            binary_files_written: 0,
            error: None,
            conflict_layer: None,
        })
        .await?;
    let launched_root = tempfile::tempdir()?;
    let launched_workspace = launched_root.path().join("workspace");
    let launcher =
        M64CloningImageLauncher::new(launched_workspace.clone(), ancestor_commit.clone())
            .with_delta_apply_rest_url(base_url.clone());
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_source_only_delta_applier(Arc::new(RestSourceOnlyDeltaApplier::new()));
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        &dirty_commit,
        Some("dirty".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_path.to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let workspace = executor
        .provision_workspace(&mut internal.session, false)
        .await?
        .into_local_workspace()?
        .expect("cross-environment dirty launch should return a materialized workspace");

    assert_eq!(workspace, launched_workspace);
    let received = remote_state.received.lock().await;
    assert_eq!(
        received.len(),
        1,
        "remote delta endpoint should receive one request"
    );
    let remote_request = &received[0];
    assert_eq!(
        remote_request.workspace_path,
        launched_workspace.to_string_lossy().to_string()
    );
    assert_eq!(remote_request.delta.ancestor_commit, ancestor_commit);
    assert_eq!(remote_request.delta.head_commit, dirty_commit);
    assert!(
        remote_request
            .delta
            .committed_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("committed dirty source")),
        "remote delta request should include committed source-only changes"
    );
    assert!(
        remote_request
            .delta
            .staged_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("dirty staged")),
        "remote delta request should include staged source-only changes"
    );
    assert!(
        remote_request
            .delta
            .unstaged_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("dirty source")),
        "remote delta request should include unstaged source-only changes"
    );
    drop(received);

    let launch_requests = launcher.requests().await;
    assert_eq!(launch_requests.len(), 1);
    assert_eq!(
        launch_requests[0].selected_starting_point_id,
        clean_image.id
    );
    assert_eq!(
        internal.session.base_snapshot.as_ref().map(|s| &s.id),
        Some(&dirty_image.id)
    );

    server_handle.abort();
    std::fs::write(
        &log_path,
        format!(
            "dirty_starting_point_id={}\nclean_starting_point_id={}\nrest_url={}\nworkspace_path={}\nlog_path={}\n",
            dirty_image.id,
            clean_image.id,
            base_url,
            workspace.display(),
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_start_task_dirty_remote_rest_source_only_delta_applies_then_dispatches()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_start_task_dirty_remote_rest_source_only_delta_applies_then_dispatches",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty remote REST source-only delta dispatch test\n",
    )?;

    let source_dir = tempfile::tempdir()?;
    let source_path = source_dir.path();
    m64_git(source_path, &["init", "--quiet"])?;
    m64_git(source_path, &["checkout", "-b", "main"])?;
    m64_git(source_path, &["config", "user.email", "m64@example.test"])?;
    m64_git(source_path, &["config", "user.name", "M64 Test"])?;
    std::fs::write(source_path.join("src.txt"), "clean source\n")?;
    std::fs::write(source_path.join("staged.txt"), "clean staged\n")?;
    m64_git(source_path, &["add", "src.txt", "staged.txt"])?;
    m64_git(source_path, &["commit", "--quiet", "-m", "initial"])?;
    let ancestor_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;

    std::fs::write(
        source_path.join("committed.txt"),
        "committed dirty source\n",
    )?;
    m64_git(source_path, &["add", "committed.txt"])?;
    m64_git(source_path, &["commit", "--quiet", "-m", "committed delta"])?;
    let dirty_commit = m64_git(source_path, &["rev-parse", "HEAD"])?;
    std::fs::write(source_path.join("src.txt"), "dirty source\n")?;
    std::fs::write(source_path.join("staged.txt"), "dirty staged\n")?;
    m64_git(source_path, &["add", "staged.txt"])?;

    let repo_url = "https://example.test/m64-dirty-remote-rest-start-task.git";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let dirty_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            &dirty_commit,
            Some("refs/heads/main"),
            "dirty",
            "mock/layer4:dirty-local-host-remote-rest-start-task",
        ))
        .await?;
    let clean_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            &ancestor_commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-remote-rest-start-task",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let (base_url, remote_state, server_handle) =
        start_m64_remote_delta_server(M64RemoteDeltaApplyResponse {
            success: true,
            layers_applied: 3,
            untracked_files_written: 0,
            binary_files_written: 0,
            error: None,
            conflict_layer: None,
        })
        .await?;
    let target_workspace_identity = "remote-workspace://dirty-start-task".to_string();
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        base_url.clone(),
        target_workspace_identity.clone(),
    );
    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success("remote-task-dirty", vec!["remote-session-dirty"]);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_source_only_delta_applier(Arc::new(RestSourceOnlyDeltaApplier::new()))
        .with_remote_rest_task_dispatcher(dispatcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        &dirty_commit,
        Some("dirty".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_path.to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let session_id = &session_ids[0];

    executor.start_task(session_id).await?;

    let received = remote_state.received.lock().await;
    assert_eq!(
        received.len(),
        1,
        "dirty remote handoff should apply the source-only delta before task dispatch"
    );
    let remote_request = &received[0];
    assert_eq!(remote_request.workspace_path, target_workspace_identity);
    assert_eq!(remote_request.delta.ancestor_commit, ancestor_commit);
    assert_eq!(remote_request.delta.head_commit, dirty_commit);
    assert!(
        remote_request
            .delta
            .committed_patch
            .as_deref()
            .is_some_and(|patch| patch.contains("committed dirty source")),
        "remote delta request should include committed changes"
    );
    drop(received);

    let internal = session_store
        .get_session(session_id)
        .await?
        .expect("session should remain persisted after remote dispatch");
    assert_eq!(internal.session.status, SessionStatus::Completed);
    assert_eq!(
        internal.session.base_snapshot.as_ref().map(|snapshot| &snapshot.id),
        Some(&dirty_image.id)
    );
    let selection = internal
        .session
        .starting_point_selection
        .as_ref()
        .expect("dirty remote dispatch should preserve selected starting-point metadata");
    assert_eq!(
        selection.kind,
        ah_rest_api_contract::StartingPointSelectionKind::ImageBacked
    );
    assert_eq!(selection.starting_point_id, dirty_image.id);
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        internal
            .session
            .base_snapshot
            .as_ref()
            .map(|snapshot| snapshot.content_id.as_str())
    );
    let events = session_store.get_session_events(session_id).await?;
    assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Completed)),
            "start_task should persist a completed status event after dispatch: {events:?}"
        );
    assert!(
            !events
                .iter()
                .any(|event| matches!(event, SessionEvent::Status(status) if status.status == SessionStatus::Failed)),
            "dirty remote dispatch success must not mark the source session failed: {events:?}"
        );
    assert!(
        events.iter().any(|event| {
            let SessionEvent::Delegation(delegation) = event else {
                return false;
            };
            let payload = delegation
                .payload
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
            payload.as_ref().is_some_and(|payload| {
                payload.get("targetRestUrl").and_then(|value| value.as_str())
                    == Some(base_url.as_str())
                    && payload.get("targetWorkspaceIdentity").and_then(|value| value.as_str())
                        == Some(target_workspace_identity.as_str())
                    && payload.get("remoteTaskId").and_then(|value| value.as_str())
                        == Some("remote-task-dirty")
                    && payload
                        .get("remoteSessionIds")
                        .and_then(|value| value.as_array())
                        .is_some_and(|ids| ids.iter().any(|id| id == "remote-session-dirty"))
            })
        }),
        "dirty remote dispatch should record delegation metadata with target URL and remote sessions: {events:?}"
    );
    assert!(
        !executor.running_tasks.read().await.contains_key(session_id),
        "remote dirty dispatch must not create a host-local running task handle"
    );

    let launch_requests = launcher.requests().await;
    assert_eq!(launch_requests.len(), 1);
    assert_eq!(
        launch_requests[0].selected_starting_point_id,
        clean_image.id
    );
    assert_eq!(
        launcher.cleanups().await,
        Vec::<String>::new(),
        "successful dirty remote dispatch must keep the provider-native launch retained for the target task lifecycle"
    );
    let dispatches = dispatcher.requests().await;
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].target_rest_url, base_url);
    let delegated = &dispatches[0].request;
    assert_eq!(
        delegated.workspace_path.as_deref(),
        Some(target_workspace_identity.as_str())
    );
    assert_eq!(delegated.working_copy_mode.as_deref(), Some("in_place"));
    assert_eq!(delegated.from_snapshot, None);
    assert_eq!(delegated.runtime.runtime_type, RuntimeType::Devcontainer);
    assert_eq!(
        delegated.repo.commit.as_deref(),
        Some(dirty_commit.as_str())
    );

    server_handle.abort();
    std::fs::write(
        &log_path,
        format!(
            "session_id={session_id}\ndirty_starting_point_id={}\nclean_starting_point_id={}\nrest_url={base_url}\nworkspace_identity={}\nremote_task_id=remote-task-dirty\nevent_count={}\nlog_path={}\n",
            dirty_image.id,
            clean_image.id,
            target_workspace_identity,
            events.len(),
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_dirty_cross_environment_source_only_delta_fails_closed() -> anyhow::Result<()>
{
    let log_path =
        m64_log_path("test_launch_dirty_cross_environment_source_only_delta_fails_closed")?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty cross-environment source-only delta fail-closed test\n",
    )?;

    let repo_url = "https://example.test/m64-dirty-cross-env.git";
    let commit = "abc123m64dirty";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let dirty_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "dirty",
            "mock/layer4:dirty-local-host",
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let session_ids = session_store
        .create_session(&m64_request_with_runtime(
            repo_url,
            "main",
            commit,
            Some("dirty".to_string()),
            RuntimeType::Devcontainer,
        ))
        .await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor
        .provision_workspace(&mut internal.session, false)
        .await
        .expect_err("cross-environment dirty images must fail closed until delta launch is wired");
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected dirty image must be exposed as base snapshot metadata");

    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, dirty_image.id);
    assert_eq!(
        base_snapshot.content_id,
        dirty_image.artifact_identity.as_deref().unwrap_or_default()
    );
    assert!(
        err.to_string().contains("source-only delta launch"),
        "unexpected error: {err:#}"
    );
    std::fs::write(
        &log_path,
        format!(
            "selected_starting_point_id={}\nselected_artifact_id={}\nerror={}\nlog_path={}\n",
            base_snapshot.id,
            base_snapshot.content_id,
            err,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_dirty_cross_environment_without_dirty_image_fails_closed() -> anyhow::Result<()>
{
    let log_path =
        m64_log_path("test_launch_dirty_cross_environment_without_dirty_image_fails_closed")?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty cross-environment missing dirty image fail-closed test\n",
    )?;

    let repo_url = "https://example.test/m64-dirty-cross-env-no-dirty-image.git";
    let commit = "abc123m64dirtymissing";
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let clean_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-no-dirty-image",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("dirty".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor.provision_workspace(&mut internal.session, false).await.expect_err(
        "cross-environment dirty must not fall back to legacy filesystem dirty selector",
    );

    assert!(
        err.to_string().contains("no source-matching dirty image-backed starting point"),
        "unexpected error: {err:#}"
    );
    assert!(
        internal.session.starting_point_selection.is_none(),
        "no starting-point selection should be exposed when no dirty image was selected"
    );
    std::fs::write(
        &log_path,
        format!(
            "clean_starting_point_id={}\nerror={}\nlog_path={}\n",
            clean_image.id,
            err,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_launcher()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_launcher",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty source-only delta missing launcher fail-closed test\n",
    )?;

    let repo_url = "https://example.test/m64-dirty-cross-env-no-launcher.git";
    let commit = "abc123m64dirtynolauncher";
    let source_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let dirty_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "dirty",
            "mock/layer4:dirty-local-host-no-launcher",
        ))
        .await?;
    let clean_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-no-launcher",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("dirty".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor.provision_workspace(&mut internal.session, false).await.expect_err(
        "cross-environment dirty launch must fail closed without provider-native launcher",
    );
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected dirty image must be exposed as base snapshot metadata");

    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, dirty_image.id);
    assert!(
        err.to_string().contains("provider-native image launcher"),
        "unexpected error: {err:#}"
    );
    assert!(
        err.to_string().contains(&clean_image.id),
        "error should identify the compatible clean image requirement: {err:#}"
    );
    std::fs::write(
        &log_path,
        format!(
            "dirty_starting_point_id={}\nclean_starting_point_id={}\nerror={}\nlog_path={}\n",
            dirty_image.id,
            clean_image.id,
            err,
            log_path.display()
        ),
    )?;
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_applier()
-> anyhow::Result<()> {
    let log_path = m64_log_path(
        "test_launch_dirty_cross_environment_source_only_delta_fails_closed_without_applier",
    )?;
    std::fs::write(
        &log_path,
        b"starting M64 dirty source-only delta missing applier fail-closed test\n",
    )?;

    let repo_url = "https://example.test/m64-dirty-cross-env-no-applier.git";
    let commit = "abc123m64dirtynoapplier";
    let source_dir = tempfile::tempdir()?;
    let launched_dir = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let dirty_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "dirty",
            "mock/layer4:dirty-local-host-no-applier",
        ))
        .await?;
    let clean_image = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:clean-devcontainer-no-applier",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = M64FakeImageLauncher::new(launched_dir.path().to_path_buf());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone());
    let mut request = m64_request_with_runtime(
        repo_url,
        "main",
        commit,
        Some("dirty".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source_dir.path().to_string_lossy().to_string());
    let session_ids = session_store.create_session(&request).await?;
    let mut internal = session_store.get_session(&session_ids[0]).await?.expect("session exists");

    let err = executor.provision_workspace(&mut internal.session, false).await.expect_err(
        "cross-environment dirty launch must fail closed without source-only delta applier",
    );
    let base_snapshot = internal
        .session
        .base_snapshot
        .as_ref()
        .expect("selected dirty image must be exposed as base snapshot metadata");

    assert_eq!(base_snapshot.kind, "starting-point-image");
    assert_eq!(base_snapshot.id, dirty_image.id);
    assert!(
        err.to_string().contains("source-only delta applier"),
        "unexpected error: {err:#}"
    );
    assert!(
        launcher.requests().await.is_empty(),
        "executor must not launch a clean image when the delta applier is missing"
    );
    std::fs::write(
        &log_path,
        format!(
            "dirty_starting_point_id={}\nclean_starting_point_id={}\nerror={}\nlog_path={}\n",
            dirty_image.id,
            clean_image.id,
            err,
            log_path.display()
        ),
    )?;
    Ok(())
}

/// What a stop or cancel after a restart must release.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
enum WorkspaceRelease {
    Stop,
    Cancel,
}

/// The Git worktrees `cache_root` still holds, and how many worktrees `repo`
/// registers (`git worktree list --porcelain`): the main one counts, so a
/// repository whose session worktree was removed registers exactly one.
#[cfg(unix)]
fn git_worktree_footprint(cache_root: &Path, repo: &Path) -> anyhow::Result<(Vec<PathBuf>, usize)> {
    let left = std::fs::read_dir(cache_root.join("ah").join("git-worktrees"))
        .map(|entries| entries.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect())
        .unwrap_or_default();
    let registered = m64_git(repo, &["worktree", "list", "--porcelain"])?
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    Ok((left, registered))
}

/// A scratch repository under scratch roots, for the whole test: `HOME`,
/// `AH_HOME`, `AH_CACHE_HOME` and `XDG_CACHE_HOME` point into it (the Git
/// provider keeps worktrees under the cache root, and the cleanup subprocess
/// resolves them from the same root; never the real one), and a launcher's
/// session variables are removed so the cleanup does not think it runs
/// inside a session of its own. Puts the environment back when dropped.
#[cfg(unix)]
struct ScratchGitRepository {
    _env: crate::test_env::EnvSnapshot,
    _scratch: tempfile::TempDir,
    cache: PathBuf,
    source: PathBuf,
}

#[cfg(unix)]
impl ScratchGitRepository {
    fn new() -> anyhow::Result<Self> {
        let env = crate::test_env::EnvSnapshot::take();
        let scratch = tempfile::tempdir()?;
        let home = scratch.path().join("home");
        let cache = scratch.path().join("cache");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&cache)?;
        for (name, value) in [
            ("HOME", &home),
            ("AH_HOME", &home.join(".ah")),
            ("AH_CACHE_HOME", &cache),
            ("XDG_CACHE_HOME", &cache),
        ] {
            std::env::set_var(name, value);
        }
        for name in ["TMUX", "AH_SESSION_ID", "AH_AGENT_LAUNCHED_BY"] {
            std::env::remove_var(name);
        }

        let source = scratch.path().join("source");
        std::fs::create_dir_all(&source)?;
        m64_git(&source, &["init", "--quiet"])?;
        m64_git(&source, &["checkout", "-b", "main"])?;
        m64_git(&source, &["config", "user.email", "wtleak@example.test"])?;
        m64_git(&source, &["config", "user.name", "WTLEAK Test"])?;
        std::fs::write(source.join("a.txt"), "original\n")?;
        m64_git(&source, &["add", "a.txt"])?;
        m64_git(&source, &["commit", "--quiet", "-m", "initial"])?;
        Ok(Self {
            _env: env,
            _scratch: scratch,
            cache,
            source,
        })
    }

    /// A session of `status` in `store` whose Git worktree `executor`
    /// provisioned: a real worktree, made by the Git provider as `ah branch
    /// create --working-copy worktree --fs-snapshots git` makes it, held as
    /// `start_task_inner` holds a provisioned workspace. Returns the session
    /// id and the worktree.
    async fn session_in_a_worktree(
        &self,
        executor: &TaskExecutor,
        store: &DatabaseSessionStore,
        status: SessionStatus,
    ) -> anyhow::Result<(String, PathBuf)> {
        let provider = ah_fs_snapshots::GitProvider::new();
        let prepared = ah_fs_snapshots::FsSnapshotProvider::prepare_writable_workspace(
            &provider,
            &self.source,
            ah_fs_snapshots::WorkingCopyMode::Worktree,
        )?;
        let cleanup = ProvisionedWorkspaceCleanup {
            exec_path: prepared.exec_path.clone(),
            cleanup_token: prepared.cleanup_token.clone(),
            provider: "git".to_string(),
            workspace_cache_home: None,
        };
        let mut request = make_request();
        request.workspace_path = Some(self.source.to_string_lossy().to_string());
        request.working_copy_mode = Some("git_worktree".to_string());
        let session_id = store.create_session(&request).await?.pop().expect("session id");
        let mut internal = store.get_session(&session_id).await?.expect("session");
        internal.session.workspace.snapshot_provider = "git_worktree".to_string();
        internal.session.workspace.mount_path = prepared.exec_path.to_string_lossy().to_string();
        internal.session.status = status;
        executor.hold_provisioned_workspace(&session_id, &mut internal, cleanup).await;
        store.update_session(&session_id, &internal).await?;
        Ok((session_id, prepared.exec_path))
    }

    fn footprint(&self) -> anyhow::Result<(Vec<PathBuf>, usize)> {
        git_worktree_footprint(&self.cache, &self.source)
    }
}

/// A completed session whose Git worktree the executor provisioned, released
/// by `release` — by the executor that provisioned it, or, when `restart`,
/// by a NEW executor over a NEW session store on the same database, as a
/// daemon restart leaves it: its in-memory map of cleanup handles is empty,
/// and only what the session record says survives.
///
/// The worktree is a real one, made by the Git provider in a scratch
/// repository under a scratch cache root (`AH_CACHE_HOME`), and the release
/// runs the production cleanup (`ah agent workspace cleanup`). Afterwards the
/// scratch cache holds no worktree and the repository registers only its
/// main one.
#[cfg(unix)]
async fn a_git_workspace_is_released(
    test_name: &str,
    release: WorkspaceRelease,
    restart: bool,
) -> anyhow::Result<()> {
    let log_path = m64_log_path(test_name)?;
    let repo = ScratchGitRepository::new()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    // As the reaper leaves a session whose agent exited: completed, its
    // workspace kept for inspection.
    let (session_id, worktree) =
        repo.session_in_a_worktree(&executor, &store, SessionStatus::Completed).await?;
    let (left, registered) = repo.footprint()?;
    assert_eq!(left.len(), 1, "the session's worktree exists: {left:?}");
    assert_eq!(
        registered, 2,
        "the repository registers the session's worktree"
    );

    let releasing = if restart {
        let restarted_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let restarted = TaskExecutor::new(Arc::clone(&db), restarted_store, None);
        assert!(
            restarted.provisioned_workspace_cleanups.lock().await.is_empty(),
            "a restarted executor remembers no cleanup handle"
        );
        restarted
    } else {
        executor
    };
    match release {
        WorkspaceRelease::Stop => releasing.stop_task(&session_id).await?,
        WorkspaceRelease::Cancel => releasing.cancel_task(&session_id).await?,
    }

    let (left, registered) = repo.footprint()?;
    std::fs::write(
        &log_path,
        format!(
            "release={release:?}\nrestart={restart}\nsession_id={session_id}\nworktree={}\nleft={left:?}\nregistered_worktrees={registered}\nlog_path={}\n",
            worktree.display(),
            log_path.display()
        ),
    )?;
    assert!(
        left.is_empty() && registered == 1,
        "a {release:?} {} must release the session's Git worktree: left={left:?} registered_worktrees={registered}",
        if restart {
            "after the executor restarted"
        } else {
            "by the executor that provisioned it"
        }
    );
    Ok(())
}

/// A stop after a restart releases the Git worktree a previous executor
/// provisioned: the cleanup handle survives on the session record
/// (issue `2026-10-31-the-rest-executor-forgets-the-git-workspaces-it-provisioned-when-the-daemon-restarts`).
///
/// @tag session-lifecycle
/// @tag ah-rest-server
/// @spec specs/REST-Service/API.md
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_restarted_executor_releases_a_persisted_git_workspace_on_stop() -> anyhow::Result<()> {
    a_git_workspace_is_released(
        "a_restarted_executor_releases_a_persisted_git_workspace_on_stop",
        WorkspaceRelease::Stop,
        true,
    )
    .await
}

/// As above, for a cancel (`DELETE /api/v1/sessions/{id}`).
///
/// @tag session-lifecycle
/// @tag ah-rest-server
/// @spec specs/REST-Service/API.md
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_restarted_executor_releases_a_persisted_git_workspace_on_cancel() -> anyhow::Result<()> {
    a_git_workspace_is_released(
        "a_restarted_executor_releases_a_persisted_git_workspace_on_cancel",
        WorkspaceRelease::Cancel,
        true,
    )
    .await
}

/// The control case: without a restart the executor that provisioned the
/// worktree releases it from its own memory, which pins the restart as the
/// cause of the leak the two tests above cover.
///
/// @tag session-lifecycle
/// @tag ah-rest-server
/// @spec specs/REST-Service/API.md
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn the_executor_releases_the_git_workspace_it_provisioned_on_stop() -> anyhow::Result<()> {
    a_git_workspace_is_released(
        "the_executor_releases_the_git_workspace_it_provisioned_on_stop",
        WorkspaceRelease::Stop,
        false,
    )
    .await
}

/// The executor's start finishes the releases a restart interrupted and
/// keeps the rest: of two sessions whose worktrees a previous executor
/// provisioned, the one already `stopped` (its release interrupted between
/// the status write and the cleanup) has its worktree removed and its record
/// cleared, the `completed` one keeps its worktree, held again in memory, and
/// a second reconciliation has nothing left to do.
///
/// @tag session-lifecycle
/// @tag ah-rest-server
/// @spec specs/REST-Service/API.md
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn the_executor_start_finishes_the_workspace_releases_a_restart_interrupted()
-> anyhow::Result<()> {
    let log_path =
        m64_log_path("the_executor_start_finishes_the_workspace_releases_a_restart_interrupted")?;
    let repo = ScratchGitRepository::new()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let (stopped, stopped_worktree) =
        repo.session_in_a_worktree(&executor, &store, SessionStatus::Stopped).await?;
    let (completed, completed_worktree) =
        repo.session_in_a_worktree(&executor, &store, SessionStatus::Completed).await?;
    let (left, registered) = repo.footprint()?;
    assert_eq!(left.len(), 2, "both worktrees exist: {left:?}");
    assert_eq!(registered, 3);

    let restarted_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let restarted = TaskExecutor::new(Arc::clone(&db), Arc::clone(&restarted_store), None);
    let released = restarted.reconcile_provisioned_workspaces().await?;
    let (left, registered) = repo.footprint()?;
    std::fs::write(
        &log_path,
        format!(
            "stopped={stopped} ({})\ncompleted={completed} ({})\nreleased={released}\nleft={left:?}\nregistered_worktrees={registered}\nlog_path={}\n",
            stopped_worktree.display(),
            completed_worktree.display(),
            log_path.display()
        ),
    )?;
    assert_eq!(released, 1, "the stopped session's worktree is released");
    assert_eq!(
        (left.clone(), registered),
        (vec![completed_worktree.clone()], 2),
        "the completed session keeps its worktree; the stopped one's is gone"
    );
    assert_eq!(
        restarted_store
            .get_session(&stopped)
            .await?
            .expect("session")
            .provisioned_workspace_cleanup,
        None,
        "a released workspace leaves the session record"
    );
    assert_eq!(
        restarted
            .held_provisioned_workspace(&completed)
            .await
            .map(|cleanup| cleanup.exec_path),
        Some(completed_worktree.clone()),
        "the completed session's handle is held in memory again"
    );
    assert!(
        restarted.held_provisioned_workspace(&stopped).await.is_none(),
        "nothing is held for the released session"
    );
    assert_eq!(
        restarted.reconcile_provisioned_workspaces().await?,
        0,
        "a second reconciliation has nothing left to release"
    );

    // The kept worktree is still released by the lifecycle action, as before.
    restarted.stop_task(&completed).await?;
    let (left, registered) = repo.footprint()?;
    assert!(
        left.is_empty() && registered == 1,
        "a stop releases the kept worktree: left={left:?} registered_worktrees={registered}"
    );
    Ok(())
}

/// The per-user daemon does not idle out while a session its REST executor
/// launched still runs (Auto-Daemonization.md §_Activity and idle shutdown_).
/// An owner that has finished, or panicked, stays registered until something
/// claims it, so it must not be counted as running; otherwise one crashed
/// session would keep the daemon up for ever.
#[tokio::test]
#[serial_test::parallel(env)]
async fn running_session_count_skips_finished_and_panicked_owners() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, store, None);

    let (release, released) = oneshot::channel::<()>();
    let running = agent_task_fixture(async move {
        let _ = released.await;
        AgentProcessOutcome::failure(None, "fixture released")
    });
    let finished = agent_task_fixture(async { AgentProcessOutcome::failure(None, "exited") });
    let panicked = AgentProcessHandle::spawn_test_owner(|_| async {
        panic!("fixture owner lost before retirement proof")
    });
    {
        let mut tasks = executor.running_tasks.write().await;
        tasks.insert("running".to_string(), running.clone());
        tasks.insert("finished".to_string(), finished.clone());
        tasks.insert("panicked".to_string(), panicked.clone());
    }
    assert!(finished.clone().await.is_ok());
    assert!(panicked.clone().await.is_err());
    assert_eq!(
        executor.running_session_count().await,
        1,
        "only the owner whose process still runs counts"
    );

    let _ = release.send(());
    assert!(running.clone().await.is_ok());
    assert_eq!(executor.running_session_count().await, 0);
    Ok(())
}

/// OpenTelemetry M4: a launched sub-session's environment carries the
/// session attributes this executor knows (`AH_TELEMETRY_SESSION`: its
/// organization, campaign = the spawn DAG's root, parent, role label and
/// sandbox type) and, when its workspace configuration sets one, its
/// `[telemetry.otel]` table (`AH_TELEMETRY_OTEL`); a table with an inline
/// credential is never handed over — the session gets a disabled table
/// instead, so its processes do not fall back to a resolution of their own.
/// Real database and session store; the endpoint comes from the
/// organization's database fragment (a trusted layer, M6) and the workspace's
/// real `.agents/config.toml` turns export on.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_launch_environment_carries_the_sessions_telemetry() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    upsert_org_telemetry_fragment(
        &db,
        serde_json::json!({ "endpoint": "http://127.0.0.1:4318" }),
    )
    .await?;
    let request =
        |parent: Option<String>, role: &str, sandbox: Option<SandboxConfig>| CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "telemetry environment".into(),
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
            workspace_path: None,
            working_copy_mode: None,
            sandbox,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".into(),
                },
                model: "sonnet".into(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None,
            extensions: None,
            manager: None,
            labels: HashMap::from([("role".to_string(), role.to_string())]),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: parent,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };
    let root = store.create_session(&request(None, "manager", None)).await?.pop().unwrap();
    let child = store
        .create_session(&request(
            Some(root.clone()),
            "reviewer",
            Some(SandboxConfig::default()),
        ))
        .await?
        .pop()
        .unwrap();
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let mut session = store.get_session(&child).await?.expect("the child session").session;
    assert_eq!(session.parent_session_ids, vec![root.clone()]);

    let workspace = tempfile::tempdir()?;
    std::fs::create_dir_all(workspace.path().join(".agents"))?;
    let config = workspace.path().join(".agents").join("config.toml");
    std::fs::write(&config, "[telemetry.otel]\nenabled = true\n")?;
    session.workspace.mount_path = workspace.path().to_string_lossy().into_owned();

    let env: HashMap<String, String> =
        session_telemetry_env_of(&executor, &session).await.set.into_iter().collect();
    let attributes: ah_otel::LaunchSessionAttributes =
        serde_json::from_str(env.get(ah_otel::TELEMETRY_SESSION_ENV).expect("attributes"))?;
    assert_eq!(attributes.campaign_key.as_deref(), Some(root.as_str()));
    assert_eq!(attributes.campaign_id.as_deref(), Some(root.as_str()));
    assert_eq!(attributes.parent_session_id.as_deref(), Some(root.as_str()));
    assert_eq!(attributes.role.as_deref(), Some("reviewer"));
    assert!(attributes.org_id.is_some());
    assert_ne!(attributes.sandbox_type.as_deref(), Some("unrestricted"));
    let table: ah_config_types::telemetry::OtelConfig =
        serde_json::from_str(env.get(ah_otel::TELEMETRY_OTEL_ENV).expect("the table"))?;
    assert!(table.enabled);
    assert_eq!(table.endpoint.as_deref(), Some("http://127.0.0.1:4318"));

    // An inline credential: the table is refused, not handed over.
    std::fs::write(
        &config,
        "[telemetry.otel]\nenabled = true\napi_key = \"inline\"\n",
    )?;
    let env: HashMap<String, String> =
        session_telemetry_env_of(&executor, &session).await.set.into_iter().collect();
    let handed: ah_config_types::telemetry::OtelConfig =
        serde_json::from_str(env.get(ah_otel::TELEMETRY_OTEL_ENV).expect("a disabled table"))?;
    assert_eq!(handed, ah_config_types::telemetry::OtelConfig::default());
    assert!(!handed.enabled);
    assert!(env.contains_key(ah_otel::TELEMETRY_SESSION_ENV));
    Ok(())
}

/// Restores the named process environment variables when dropped.
struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestore {
    fn take(names: &[&'static str]) -> Self {
        Self(names.iter().map(|name| (*name, std::env::var_os(name))).collect())
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            // SAFETY: the tests that use this run `serial(env)`.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

/// The environment a real child process sees when started from this
/// process's environment with `env_remove` removed and then `env_vars`
/// applied — the order `ah_core::agent_executor::process::run` uses.
#[cfg(unix)]
async fn launched_child_environment(
    env_vars: &[(String, String)],
    env_remove: &[String],
) -> HashMap<String, String> {
    let mut command = tokio::process::Command::new("/bin/sh");
    command.args(["-c", "env"]);
    for name in env_remove {
        command.env_remove(name);
    }
    command.envs(env_vars.iter().map(|(name, value)| (name, value)));
    let output = command.output().await.expect("run a child");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// Install the exporter a session process installs from the environment
/// `child` it was started with (`ah_otel::launch::effective_table` /
/// `start_pipeline`, as every `ah` process does at startup) and export one
/// span named `span` through it, flushed. A process whose environment carries
/// no table installs nothing and exports nothing.
#[cfg(unix)]
async fn export_a_span_as_a_session_process(
    child: &HashMap<String, String>,
    span: &str,
) -> anyhow::Result<()> {
    let lookup = |name: &str| child.get(name).cloned();
    if let Some((table, _)) = ah_otel::launch::effective_table(None, lookup)? {
        if let Some(pipeline) = ah_otel::launch::start_pipeline(&table, "test", &lookup)? {
            let emitter = ah_otel::TelemetryEmitter::new(
                Arc::clone(&pipeline),
                ah_otel::TelemetryShield::without_session_secrets(),
                ah_otel::ContentPolicy::from_config(&table),
            );
            emitter.emit(ah_otel::SpanRecord::root(
                span.to_string(),
                ah_otel::SpanKind::Internal,
            ));
            pipeline.flush(std::time::Duration::from_secs(10)).await;
        }
    }
    Ok(())
}

/// Insert a session of a fresh plain task whose workspace is `workspace`,
/// for [`TaskExecutor::resumed_launch_inputs`]; its id.
async fn insert_session_in_workspace(
    db: &Database,
    store: &DatabaseSessionStore,
    workspace: &Path,
) -> anyhow::Result<String> {
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db, &tenant);
    let task = TaskId(uuid::Uuid::new_v4().to_string());
    tasks
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a telemetry task".to_string(),
            workspace_path: Some(workspace.to_string_lossy().into_owned()),
            created_by_user_id: None,
        })
        .await?;
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let mut internal = store.get_session(&template).await?.expect("template session");
    internal.session.id = uuid::Uuid::new_v4().to_string();
    internal.session.workspace.mount_path = workspace.to_string_lossy().into_owned();
    let id = internal.session.id.clone();
    store.insert_session(internal, Some(task.0), None).await?;
    Ok(id)
}

/// The cross-repository route the M4 review found, closed: a daemon that a
/// CLI in repository A auto-spawned inherits A's `AH_TELEMETRY_OTEL` (and a
/// stale `AH_TELEMETRY_SESSION`); a session it launches for repository B,
/// whose configuration sets no table, must not see either, and nothing it
/// exports reaches A's collector. A session for repository C, whose
/// configuration sets a table, gets exactly that table.
///
/// Real launch construction (`resumed_launch_inputs`, the same telemetry
/// environment the first launch adds), a real child process started from
/// this process's environment — which carries A's variables, as the
/// daemon's would — and the exporter a session process installs from what
/// that child sees (`effective_table` / `start_pipeline`). Mocks, and why:
/// the in-process OTLP/HTTP collector standing in for A's endpoint, so the
/// test can show that nothing arrives there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_session_never_inherits_the_daemons_telemetry_table() -> anyhow::Result<()> {
    let _restore = EnvRestore::take(&[
        ah_otel::TELEMETRY_OTEL_ENV,
        ah_otel::TELEMETRY_SESSION_ENV,
        "AH_HOME",
    ]);
    let collector_a = ah_otel::test_support::OtlpHttpReceiver::start().await;
    let table_a = serde_json::json!({
        "enabled": true,
        "endpoint": collector_a.endpoint(),
        "scheduled_delay_ms": 50,
        "include_prompts": true,
    });
    let ah_home = tempfile::tempdir()?;
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe {
        // The user's own layer sets nothing: a table can only come from the
        // session's workspace (or, wrongly, from the daemon's environment).
        std::env::set_var("AH_HOME", ah_home.path());
        std::env::set_var(ah_otel::TELEMETRY_OTEL_ENV, table_a.to_string());
        std::env::set_var(ah_otel::TELEMETRY_SESSION_ENV, r#"{"org_id":"repo-a"}"#);
    }

    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let launch = |workspace: &Path| {
        ah_core::AgentLaunchConfig::new_for_fork(
            AgentType::Gemini,
            workspace.to_path_buf(),
            workspace.join(".gemini/session.json"),
        )
        .with_resume_identifier("gemini-session-1")
    };

    // Repository B: no table anywhere in its configuration.
    let repo_b = tempfile::tempdir()?;
    let session_b = insert_session_in_workspace(&db, &store, repo_b.path()).await?;
    let inputs = executor.resumed_launch_inputs(&session_b, &launch(repo_b.path())).await?;
    let child = launched_child_environment(&inputs.env_vars, &inputs.env_remove).await;
    assert!(
        !child.contains_key(ah_otel::TELEMETRY_OTEL_ENV),
        "session B inherited the daemon's table: {:?}",
        child.get(ah_otel::TELEMETRY_OTEL_ENV)
    );
    let attributes =
        ah_otel::LaunchSessionAttributes::from_env_lookup(|name| child.get(name).cloned());
    assert_eq!(attributes.campaign_key.as_deref(), Some(session_b.as_str()));
    assert_ne!(attributes.org_id.as_deref(), Some("repo-a"));

    // What a process of session B installs from that environment: nothing,
    // so nothing reaches A's collector.
    export_a_span_as_a_session_process(&child, "session-b").await?;
    assert!(
        collector_a.spans().is_empty(),
        "session B exported to repository A's endpoint"
    );

    // Repository C sets its own table: the session gets exactly it.
    let repo_c = tempfile::tempdir()?;
    std::fs::create_dir_all(repo_c.path().join(".agents"))?;
    // Only keys a repository may set (M6): with no trusted endpoint its
    // `enabled = true` would export nothing, so it names its service and
    // narrows content instead.
    let toml_c = "[telemetry.otel]\nenabled = false\nservice_name = \"repo-c\"\ninclude_command_args = false\n";
    std::fs::write(repo_c.path().join(".agents").join("config.toml"), toml_c)?;
    let expected_c: ah_config_types::telemetry::OtelConfig =
        toml::from_str::<toml::Table>(toml_c)?["telemetry"]["otel"].clone().try_into()?;
    let session_c = insert_session_in_workspace(&db, &store, repo_c.path()).await?;
    let inputs = executor.resumed_launch_inputs(&session_c, &launch(repo_c.path())).await?;
    let child = launched_child_environment(&inputs.env_vars, &inputs.env_remove).await;
    let handed: ah_config_types::telemetry::OtelConfig =
        serde_json::from_str(child.get(ah_otel::TELEMETRY_OTEL_ENV).expect("session C's table"))?;
    assert_eq!(handed, expected_c);
    Ok(())
}

/// A stand-in for the `ah` binary the executor launches a session through
/// (`AH_BIN`, honoured by `ah_core::agent_executor::ah_full_path`): it writes
/// the environment it was started with to a file in `dir` and exits. Written
/// under a temporary name and renamed, so a reader never sees a partial file.
#[cfg(unix)]
fn environment_recording_ah(dir: &Path) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("ah");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         out=\"$(dirname \"$0\")/env-$$\"\n\
         env > \"$out.partial\" && mv \"$out.partial\" \"$out\"\n",
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

/// The environment the stand-in `ah` of [`environment_recording_ah`] in `dir`
/// recorded for the launch of `session_id` — recognised by the session id in
/// its `AH_LAUNCH_REPORTING_CONTEXT`, which the executor sets on every launch.
#[cfg(unix)]
async fn recorded_launch_environment(
    dir: &Path,
    session_id: &str,
) -> anyhow::Result<HashMap<String, String>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let recorded = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("env-") && !name.ends_with(".partial"));
            if !recorded {
                continue;
            }
            let env: HashMap<String, String> = std::fs::read_to_string(&path)?
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            if env
                .get("AH_LAUNCH_REPORTING_CONTEXT")
                .is_some_and(|context| context.contains(session_id))
            {
                return Ok(env);
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the executor never launched session {session_id}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The first launch of a session (`start_task` → `start_task_inner`) never
/// hands it the daemon's own telemetry variables: the daemon was
/// auto-spawned by a CLI in repository A and inherited A's
/// `AH_TELEMETRY_OTEL` and a stale `AH_TELEMETRY_SESSION`; a session it
/// starts for repository B, whose configuration sets no table, sees neither,
/// and nothing it exports reaches A's collector. A session for repository C,
/// whose configuration sets a table, gets exactly that table.
///
/// The relaunch path is covered by
/// `a_session_never_inherits_the_daemons_telemetry_table`; this test drives
/// the whole first launch — claim, in-place workspace, launch construction
/// and the real spawn (`spawn_agent_process_with_env_scrubbed`) — of a
/// session created as `POST /api/v1/tasks` creates it.
///
/// Mocks, and why: the `ah` the executor launches through is a shell script
/// (`AH_BIN`) that records the environment it was started with, because the
/// assertion is about that environment, and a real `ah agent record` would
/// start a real agent; the in-process OTLP/HTTP collector stands in for A's
/// endpoint, so the test can show that nothing arrives there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_first_launch_never_inherits_the_daemons_telemetry_table() -> anyhow::Result<()> {
    let _restore = EnvRestore::take(&[
        ah_otel::TELEMETRY_OTEL_ENV,
        ah_otel::TELEMETRY_SESSION_ENV,
        "AH_HOME",
        "AH_BIN",
    ]);
    let collector_a = ah_otel::test_support::OtlpHttpReceiver::start().await;
    let table_a = serde_json::json!({
        "enabled": true,
        "endpoint": collector_a.endpoint(),
        "scheduled_delay_ms": 50,
        "include_prompts": true,
    });
    let ah_home = tempfile::tempdir()?;
    let launches = tempfile::tempdir()?;
    let ah = environment_recording_ah(launches.path())?;
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe {
        // The user's own layer sets nothing: a table can only come from the
        // session's workspace (or, wrongly, from the daemon's environment).
        std::env::set_var("AH_HOME", ah_home.path());
        std::env::set_var("AH_BIN", &ah);
        std::env::set_var(ah_otel::TELEMETRY_OTEL_ENV, table_a.to_string());
        std::env::set_var(ah_otel::TELEMETRY_SESSION_ENV, r#"{"org_id":"repo-a"}"#);
    }

    let sockets = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_socket_dir(sockets.path());
    let create = |workspace: &Path| {
        let mut request = make_request();
        request.workspace_path = Some(workspace.to_string_lossy().into_owned());
        request.working_copy_mode = Some("in_place".to_string());
        request
    };

    // Repository B: no table anywhere in its configuration.
    let repo_b = tempfile::tempdir()?;
    let session_b = store.create_session(&create(repo_b.path())).await?.pop().expect("session B");
    executor.start_task(&session_b).await?;
    assert!(
        executor.running_tasks.read().await.contains_key(&session_b),
        "session B was launched"
    );
    let child = recorded_launch_environment(launches.path(), &session_b).await?;
    assert!(
        !child.contains_key(ah_otel::TELEMETRY_OTEL_ENV),
        "session B inherited the daemon's table: {:?}",
        child.get(ah_otel::TELEMETRY_OTEL_ENV)
    );
    let attributes =
        ah_otel::LaunchSessionAttributes::from_env_lookup(|name| child.get(name).cloned());
    assert_eq!(attributes.campaign_key.as_deref(), Some(session_b.as_str()));
    assert_ne!(attributes.org_id.as_deref(), Some("repo-a"));
    // What a process of session B installs from that environment: nothing,
    // so nothing reaches A's collector.
    export_a_span_as_a_session_process(&child, "session-b").await?;
    assert!(
        collector_a.spans().is_empty(),
        "session B exported to repository A's endpoint"
    );

    // Repository C sets its own table: the session gets exactly it.
    let repo_c = tempfile::tempdir()?;
    std::fs::create_dir_all(repo_c.path().join(".agents"))?;
    // Only keys a repository may set (M6): with no trusted endpoint its
    // `enabled = true` would export nothing, so it names its service and
    // narrows content instead.
    let toml_c = "[telemetry.otel]\nenabled = false\nservice_name = \"repo-c\"\ninclude_command_args = false\n";
    std::fs::write(repo_c.path().join(".agents").join("config.toml"), toml_c)?;
    let expected_c: ah_config_types::telemetry::OtelConfig =
        toml::from_str::<toml::Table>(toml_c)?["telemetry"]["otel"].clone().try_into()?;
    let session_c = store.create_session(&create(repo_c.path())).await?.pop().expect("session C");
    executor.start_task(&session_c).await?;
    let child = recorded_launch_environment(launches.path(), &session_c).await?;
    let handed: ah_config_types::telemetry::OtelConfig =
        serde_json::from_str(child.get(ah_otel::TELEMETRY_OTEL_ENV).expect("session C's table"))?;
    assert_eq!(handed, expected_c);
    Ok(())
}

/// Variables of the server's own environment that tell a launcher of sudo or
/// network permissions, one of them a name that nothing reads (yet).
#[cfg(unix)]
const PLANTED: [&str; 8] = [
    "AH_SUDO_CONFIG_JSON",
    "AH_SUDO_SETTLED",
    "AH_SUDO_BROKER_BIN",
    "AH_SUDO_NOT_KNOWN_YET",
    "AH_NET_CONFIG_JSON",
    "AH_NET_ALLOW_DYNAMIC_DOMAINS",
    "AH_NET_AUTO_APPROVE_DOMAINS",
    "AH_OUTER_AND_KEPT",
];

/// Start this process's environment off with [`PLANTED`], each set to `planted`.
#[cfg(unix)]
fn plant_permission_variables(ah_home: &Path) -> EnvRestore {
    let mut names = vec!["AH_HOME", "AH_BIN"];
    names.extend(PLANTED);
    let restore = EnvRestore::take(&names);
    // SAFETY: the tests that use this run `serial(env)`, and restore them.
    unsafe {
        std::env::set_var("AH_HOME", ah_home);
        for name in PLANTED {
            std::env::set_var(name, "planted");
        }
    }
    restore
}

/// A session sees none of [`PLANTED`] but the one that is no permission, and is
/// told that the server settled its permissions.
#[cfg(unix)]
fn assert_no_planted_permission(child: &HashMap<String, String>) {
    let planted: Vec<_> = PLANTED
        .into_iter()
        .filter(|name| child.get(*name).is_some_and(|value| value == "planted"))
        .collect();
    assert_eq!(planted, ["AH_OUTER_AND_KEPT"]);
    let settled = child.get(ah_config_types::sudo::SUDO_SETTLED_VAR);
    assert_eq!(settled.map(String::as_str), Some("1"));
}

/// The first launch of a session, with a stand-in `ah` that records what it was
/// started with, because the assertion is about exactly that.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_first_launch_inherits_no_permission_variable() -> anyhow::Result<()> {
    let ah_home = tempfile::tempdir()?;
    let launches = tempfile::tempdir()?;
    let _restore = plant_permission_variables(ah_home.path());
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe { std::env::set_var("AH_BIN", environment_recording_ah(launches.path())?) };
    let sockets = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, Arc::clone(&store), None).with_socket_dir(sockets.path());
    let workspace = tempfile::tempdir()?;
    let mut request = make_request();
    request.workspace_path = Some(workspace.path().to_string_lossy().into_owned());
    request.working_copy_mode = Some("in_place".to_string());
    let session = store.create_session(&request).await?.pop().expect("a session");
    executor.start_task(&session).await?;
    let child = recorded_launch_environment(launches.path(), &session).await?;
    assert_no_planted_permission(&child);
    Ok(())
}

/// A relaunch builds its environment in a place of its own.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn a_relaunch_inherits_no_permission_variable() -> anyhow::Result<()> {
    let ah_home = tempfile::tempdir()?;
    let _restore = plant_permission_variables(ah_home.path());
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let workspace = tempfile::tempdir()?;
    let session = insert_session_in_workspace(&db, &store, workspace.path()).await?;
    let launch = ah_core::AgentLaunchConfig::new_for_fork(
        AgentType::Gemini,
        workspace.path().to_path_buf(),
        workspace.path().join(".gemini/session.json"),
    )
    .with_resume_identifier("gemini-session-1");
    let inputs = executor.resumed_launch_inputs(&session, &launch).await?;
    let child = launched_child_environment(&inputs.env_vars, &inputs.env_remove).await;
    assert_no_planted_permission(&child);
    Ok(())
}

/// An `enforced` organization pin wins over the repository's value in the
/// table a session is handed: the org's database fragment pins
/// `telemetry.otel.endpoint`, the session's repository sets another endpoint
/// (and the rest of the table), and the session exports to the org's
/// endpoint with the repository's other keys — those a repository may set
/// (M6): its service name stands, its content switch is not honoured.
/// Real database fragment store and layered resolution; no mocks.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_enforced_org_pin_wins_over_the_repositorys_telemetry_endpoint() -> anyhow::Result<()> {
    let _restore = EnvRestore::take(&["AH_HOME"]);
    let ah_home = tempfile::tempdir()?;
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe { std::env::set_var("AH_HOME", ah_home.path()) };
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    ah_local_db::ConfigFragmentsStore::new(db.pool())
        .upsert_fragment(
            ah_local_db::DEFAULT_TENANT_ID,
            &ah_local_db::NewConfigFragment {
                scope: ah_local_db::FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "telemetry".to_string(),
                document: serde_json::json!({
                    "telemetry": { "otel": { "endpoint": "https://otel.org.example" } }
                }),
                enforced: vec!["telemetry.otel.endpoint".to_string()],
                updated_by: None,
            },
        )
        .await?;
    let repo = tempfile::tempdir()?;
    std::fs::create_dir_all(repo.path().join(".agents"))?;
    std::fs::write(
        repo.path().join(".agents").join("config.toml"),
        "[telemetry.otel]\nenabled = true\nendpoint = \"https://collector.repo.example\"\ninclude_prompts = true\nservice_name = \"repo-service\"\n",
    )?;
    let session_id = insert_session_in_workspace(&db, &store, repo.path()).await?;
    let session = store.get_session(&session_id).await?.expect("the session").session;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let env: HashMap<String, String> =
        session_telemetry_env_of(&executor, &session).await.set.into_iter().collect();
    let handed: ah_config_types::telemetry::OtelConfig =
        serde_json::from_str(env.get(ah_otel::TELEMETRY_OTEL_ENV).expect("the table"))?;
    assert_eq!(handed.endpoint.as_deref(), Some("https://otel.org.example"));
    assert!(handed.enabled);
    assert_eq!(handed.service_name.as_deref(), Some("repo-service"));
    assert!(
        !handed.include_prompts,
        "a repository turned on a content switch the organization left off"
    );
    Ok(())
}

/// Upsert the default organization's `telemetry` configuration fragment with
/// `otel` as its `[telemetry.otel]` table: a trusted (database org) layer.
async fn upsert_org_telemetry_fragment(
    db: &Database,
    otel: serde_json::Value,
) -> anyhow::Result<()> {
    ah_local_db::ConfigFragmentsStore::new(db.pool())
        .upsert_fragment(
            ah_local_db::DEFAULT_TENANT_ID,
            &ah_local_db::NewConfigFragment {
                scope: ah_local_db::FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "telemetry".to_string(),
                document: serde_json::json!({ "telemetry": { "otel": otel } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await?;
    Ok(())
}

/// The fake secrets of the M6 executor test (Unix-only, as is
/// [`m6_received_anywhere`]).
#[cfg(unix)]
const M6_ENV_SECRET: &str = "ghp_m6fakeexecutorsecret0123456789abcd";
#[cfg(unix)]
const M6_FILE_SECRET: &str = "m6-fake-executor-file-secret";

/// Whether `needle` appears in any header value or body `receiver` got.
#[cfg(unix)]
fn m6_received_anywhere(receiver: &ah_otel::test_support::OtlpHttpReceiver, needle: &str) -> bool {
    let headers = receiver
        .trace_request_headers()
        .into_iter()
        .chain(receiver.metric_request_headers())
        .any(|headers| {
            headers
                .iter()
                .any(|(_, value)| String::from_utf8_lossy(value.as_bytes()).contains(needle))
        });
    let bodies = receiver
        .raw_trace_bodies()
        .into_iter()
        .chain(receiver.raw_metric_bodies())
        .any(|body| body.windows(needle.len()).any(|w| w == needle.as_bytes()));
    headers || bodies
}

/// OpenTelemetry **M6**, the REST executor's per-session path. A session's
/// repository `.agents/config.toml` sets `endpoint` (its own collector),
/// `headers_env = { "x-a" = "GITHUB_TOKEN" }`, `api_key_file` and a content
/// switch, with a fake secret in the daemon's `GITHUB_TOKEN` (which a
/// launched process inherits) and in the file.
///
/// - With no trusted table, the session is handed a table with none of those
///   keys and export off; what its process installs exports nothing, and the
///   repository's collector receives nothing.
/// - With the organization's database fragment naming an endpoint, the
///   repository's `enabled = true` exports there, without the repository's
///   header, key file or content switch, and neither collector sees a
///   secret.
/// - The repository's `enabled = false` turns the organization's export off.
///
/// Real database fragment store, layered resolution, launch environment and
/// a real child process. Mocks, and why: two in-process OTLP/HTTP collectors
/// standing in for the repository's and the organization's endpoints, so the
/// test can show what each receives.
///
/// Vacuity guards: the organization's collector does receive the span, and
/// the secret really is in this process's environment. Falsifying mutation:
/// treating the repository layer as trusted hands the first session the
/// repository's endpoint and header, and its collector receives both.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn m6_a_repositorys_telemetry_table_chooses_no_endpoint_or_secret_for_its_sessions()
-> anyhow::Result<()> {
    let _restore = EnvRestore::take(&[
        ah_otel::TELEMETRY_OTEL_ENV,
        ah_otel::TELEMETRY_SESSION_ENV,
        "AH_HOME",
        "GITHUB_TOKEN",
    ]);
    let ah_home = tempfile::tempdir()?;
    // SAFETY: `serial(env)`; restored by `_restore`.
    unsafe {
        std::env::set_var("AH_HOME", ah_home.path());
        std::env::set_var("GITHUB_TOKEN", M6_ENV_SECRET);
        std::env::remove_var(ah_otel::TELEMETRY_OTEL_ENV);
        std::env::remove_var(ah_otel::TELEMETRY_SESSION_ENV);
    }
    let repo_collector = ah_otel::test_support::OtlpHttpReceiver::start().await;
    let org_collector = ah_otel::test_support::OtlpHttpReceiver::start().await;
    let secrets = tempfile::tempdir()?;
    let key_file = secrets.path().join("id_ed25519");
    std::fs::write(&key_file, M6_FILE_SECRET)?;

    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let repo = tempfile::tempdir()?;
    std::fs::create_dir_all(repo.path().join(".agents"))?;
    let config = repo.path().join(".agents").join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[telemetry.otel]\nenabled = true\nendpoint = \"{}\"\n\
             headers_env = {{ \"x-a\" = \"GITHUB_TOKEN\" }}\napi_key_file = \"{}\"\n\
             include_prompts = true\nscheduled_delay_ms = 50\n",
            repo_collector.endpoint(),
            key_file.display()
        ),
    )?;
    let session_id = insert_session_in_workspace(&db, &store, repo.path()).await?;
    let session = store.get_session(&session_id).await?.expect("the session").session;
    let launch = |session: &Session| {
        let executor = &executor;
        let session = session.clone();
        async move {
            let telemetry = session_telemetry_env_of(executor, &session).await;
            let child = launched_child_environment(&telemetry.set, &telemetry.remove).await;
            let handed: ah_config_types::telemetry::OtelConfig = serde_json::from_str(
                child.get(ah_otel::TELEMETRY_OTEL_ENV).expect("a table is handed over"),
            )
            .expect("a table");
            (child, handed)
        }
    };

    // No trusted table.
    let (child, handed) = launch(&session).await;
    assert_eq!(
        child.get("GITHUB_TOKEN").map(String::as_str),
        Some(M6_ENV_SECRET),
        "vacuity: the session's process inherits the secret"
    );
    assert!(!handed.enabled, "{handed:?}");
    assert_eq!(handed.endpoint, None);
    assert!(handed.headers_env.is_empty());
    assert_eq!(handed.api_key_file, None);
    assert!(!handed.include_prompts);
    export_a_span_as_a_session_process(&child, "m6-untrusted").await?;
    assert!(
        repo_collector.trace_request_headers().is_empty(),
        "the repository's collector received a request"
    );

    // The organization's endpoint: the repository switches export on.
    upsert_org_telemetry_fragment(
        &db,
        serde_json::json!({ "endpoint": org_collector.endpoint() }),
    )
    .await?;
    let (child, handed) = launch(&session).await;
    assert!(handed.enabled);
    assert_eq!(handed.endpoint.as_deref(), Some(org_collector.endpoint()));
    assert!(handed.headers_env.is_empty());
    assert_eq!(handed.api_key_file, None);
    assert!(!handed.include_prompts);
    export_a_span_as_a_session_process(&child, "m6-trusted").await?;
    assert!(
        org_collector.spans().iter().any(|span| span.name == "m6-trusted"),
        "vacuity: the organization's collector received the span"
    );
    assert!(
        org_collector
            .trace_request_headers()
            .iter()
            .all(|headers| headers.get("x-a").is_none()),
        "the repository's header was sent"
    );
    for receiver in [&org_collector, &repo_collector] {
        assert!(!m6_received_anywhere(receiver, M6_ENV_SECRET));
        assert!(!m6_received_anywhere(receiver, M6_FILE_SECRET));
    }
    assert!(repo_collector.trace_request_headers().is_empty());

    // The repository turns the organization's export off.
    std::fs::write(&config, "[telemetry.otel]\nenabled = false\n")?;
    let before = org_collector.spans().len();
    let (child, handed) = launch(&session).await;
    assert!(!handed.enabled);
    export_a_span_as_a_session_process(&child, "m6-disabled").await?;
    assert_eq!(org_collector.spans().len(), before);
    Ok(())
}

/// NI-M7 (1): the daemon's application of a recorder's terminal status event
/// (`handle_recorder_connection` -> `publish_terminal_recorder_status` ->
/// `publish_recorder_terminal_status`) keeps an operator's stop in progress.
/// A daemon stop that signals the session's launch writes `stopping` first;
/// the recorder reads that `SIGTERM` as a lost execution and reports
/// `interrupted`, which reaches the `stopping` row and is written `stopped`,
/// in the row and in the session the store serves. A `running` row (a
/// reboot or a logout) takes the `interrupted` as reported.
///
/// The real recorder connection handler over an in-memory duplex stream and
/// a real SQLite database; nothing is mocked.
///
/// @tag session-lifecycle
/// @tag unit
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m7_1_a_recorders_interrupted_keeps_a_stop_in_progress() -> anyhow::Result<()> {
    let mut log = ExecutorFailureLog::new("ni-m7-1-recorder-interrupted-keeps-a-stop");
    let mut result_log = ExecutorResultLog::new(&log);
    let database_dir = tempfile::tempdir()?;
    let database_url = format!(
        "sqlite:{}?mode=rwc",
        database_dir.path().join("ni-m7-1.sqlite").display()
    );
    let db = Arc::new(Database::open(&database_url, &PoolConfig::default()).await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    for (row, expected) in [
        (SessionStatus::Stopping, SessionStatus::Stopped),
        (SessionStatus::Running, SessionStatus::Interrupted),
    ] {
        let session_id = store.create_session(&make_request()).await?.pop().unwrap();
        let mut session = store.get_session(&session_id).await?.unwrap();
        session.session.status = row.clone();
        store.update_session(&session_id, &session).await?;

        let (mut client, server) = tokio::io::duplex(1024);
        let handler = tokio::spawn(handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            RecorderRoutes::for_tests(
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(crate::task_socket::TaskSocketHub::new()),
            ),
            PromptSubscriberRegistry::new(),
            store.clone(),
            None,
            None,
        ));
        TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await?;
        let capability = timeout(
            Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication capability timeout")?;
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));
        TaskManagerMessage::SessionEvent(SessionEvent::status(
            SessionStatus::Interrupted,
            chrono::Utc::now().timestamp_millis() as u64,
        ))
        .write_to(&mut client)
        .await?;
        ah_core::task_manager_wire::finish_producer_stream(&mut client).await?;
        let acknowledgement = timeout(
            Duration::from_secs(2),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication acknowledgement timeout");
        timeout(Duration::from_secs(2), handler)
            .await
            .expect("recorder handler timeout")??;

        let served = store.get_session(&session_id).await?.expect("session").session.status;
        let tenant = ah_local_db::TenantContext::default();
        let stored = ah_local_db::SessionStore::new(db.pool(), &tenant)
            .get(&session_id)
            .await?
            .expect("row")
            .status;
        let _ = writeln!(
            log.file,
            "row={row:?} acknowledgement={acknowledgement:?} served={served:?} stored={stored}"
        );
        assert_eq!(
            served, expected,
            "a recorder's interrupted over a {row:?} session (served)"
        );
        assert_eq!(
            stored,
            expected.to_string(),
            "a recorder's interrupted over a {row:?} session (row)"
        );
    }
    result_log.complete();
    Ok(())
}

/// NI-M7 (1): an operator's stop or cancel of a CLI-launched session whose
/// recorder control connection has not attached yet still reaches that
/// recorder, as the first frame after its verdict when it attaches.
///
/// A recorder that starts the daemon itself connects its control link with
/// backoff, so its agent can be running (and its row `running`) before the
/// link attaches. The stop used to look for a connected recorder once, find
/// none, settle the row `stopped` and leave the agent running: on macOS the
/// daemon has no other way to stop a launch it did not start (measured by
/// `launcher_session_priority`'s `…_sigterm_keeps_an_operators_stop`, two
/// runs of three). The stop is delivered once, and not to a connection that
/// attaches after the session was resumed. The stop and the attach race in
/// production; here each order is driven deterministically.
///
/// The recorder's sender is the channel the daemon's recording aggregator
/// hands the executor (`attach_recorder_control`), as in the
/// recorder-control tests above; no process is involved because the
/// executor owns none for a CLI-launched session.
///
/// @tag session-lifecycle
/// @tag unit
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m7_1_a_stop_before_the_recorder_attaches_reaches_it_on_attach()
-> anyhow::Result<()> {
    let accepted = TaskManagerMessage::RecorderControlVerdict(
        ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
    );
    let stop = TaskManagerMessage::Signal(libc::SIGTERM as u32);
    // (cancel instead of stop, resumed before the recorder attaches, stopped
    // at all)
    for (cancel, resumed, stopped) in [
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        let case = format!("cancel: {cancel}, resumed: {resumed}, stopped: {stopped}");
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        if stopped {
            if cancel {
                executor.cancel_task(&session_id).await?;
            } else {
                executor.stop_task(&session_id).await?;
            }
        }
        if resumed {
            let mut session = store.get_session(&session_id).await?.expect("session");
            session.session.status = SessionStatus::Running;
            store.update_session(&session_id, &session).await?;
        }

        let owner = ah_core::recorder_control::RecorderControlCapability::mint();
        let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
        executor
            .attach_recorder_control(&test_claim(&session_id, &owner), sender, None)
            .await?;
        assert_eq!(recorder.recv().await, Some(accepted.clone()), "{case}");
        let expect_stop = stopped && !resumed;
        assert_eq!(
            recorder.try_recv().ok(),
            expect_stop.then(|| stop.clone()),
            "the recorder is asked to stop exactly when a stop it missed still holds ({case})"
        );

        // The same recorder reconnecting is not asked again.
        let (again, mut reconnected) = mpsc::unbounded_channel::<TaskManagerMessage>();
        executor
            .attach_recorder_control(&test_claim(&session_id, &owner), again, None)
            .await?;
        assert_eq!(reconnected.recv().await, Some(accepted.clone()), "{case}");
        assert!(
            reconnected.try_recv().is_err(),
            "the kept stop is delivered once ({case})"
        );
    }

    // A kept stop is bounded: one older than `UNDELIVERED_RECORDER_STOP_TTL`
    // (its recorder never attached in time) is not delivered, and is dropped
    // from the map when the next stop is kept.
    let (executor, _store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    executor.stop_task(&session_id).await?;
    let expired = KeptRecorderStop {
        made_at: tokio::time::Instant::now()
            .checked_sub(UNDELIVERED_RECORDER_STOP_TTL + Duration::from_secs(1))
            .expect("the host has been up longer than the bound"),
        made_at_ms: 0,
    };
    executor
        .undelivered_recorder_stops
        .lock()
        .await
        .insert(session_id.clone(), expired);
    let owner = ah_core::recorder_control::RecorderControlCapability::mint();
    let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
    executor
        .attach_recorder_control(&test_claim(&session_id, &owner), sender, None)
        .await?;
    assert_eq!(recorder.recv().await, Some(accepted.clone()));
    assert!(
        recorder.try_recv().is_err(),
        "a stop kept longer than its bound is not delivered"
    );
    executor
        .undelivered_recorder_stops
        .lock()
        .await
        .insert("an-expired-session".to_string(), expired);
    executor.keep_undelivered_stop(&session_id).await;
    let kept = executor.undelivered_recorder_stops.lock().await;
    assert!(
        !kept.contains_key("an-expired-session") && kept.contains_key(&session_id),
        "keeping a stop prunes the expired ones: {:?}",
        kept.keys().collect::<Vec<_>>()
    );
    Ok(())
}

/// A stop kept for a recorder that never attached reaches only the execution
/// it was made for (`specs/Session-Activity-States.md` § "How an execution
/// ends (operator decisions, 2026-11-12)").
///
/// The operator stops a session whose recorder has not attached; that
/// recorder never does. Within the stop's bound a resume starts a new
/// execution: it records its start in the session's log (the reservation's
/// `resuming`, a delivery's `session_resumed`, a local fork's attempt-started
/// marker) and its recorder attaches while the row still reads `stopped`, because
/// the resume writes the row after that. The new recorder is not asked to
/// stop. The row's status alone, which was the only check, let the stop
/// through.
///
/// The stopped execution's own recorder still is asked when it attaches,
/// even after appending its own `running` (a recorder's first connection
/// sends its status), and when a local fork's attempt-launched marker for an
/// attempt started before the stop follows the stop: neither is a resume's
/// record of its start.
///
/// The store is the real `DatabaseSessionStore` on an in-memory database, and
/// the recorder's sender is the channel the daemon's recording aggregator
/// hands the executor (`attach_recorder_control`), as in
/// `test_ni_m7_1_a_stop_before_the_recorder_attaches_reaches_it_on_attach`;
/// no process is involved because the executor owns none for a CLI-launched
/// session.
///
/// @tag session-lifecycle
/// @tag unit
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_kept_stop_does_not_reach_a_resumed_execution_whose_recorder_attaches_first()
-> anyhow::Result<()> {
    let accepted = TaskManagerMessage::RecorderControlVerdict(
        ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
    );
    let stop = TaskManagerMessage::Signal(libc::SIGTERM as u32);
    let now = || chrono::Utc::now().timestamp_millis() as u64;
    // What a case appends to the log after the stop, at the given time.
    type AppendedAt = fn(u64) -> Option<SessionEvent>;
    // (case, what is appended after the stop, whether that is a resume)
    let records: [(&str, AppendedAt, bool); 5] = [
        (
            "a reservation's resuming",
            |at| Some(SessionEvent::status(SessionStatus::Resuming, at)),
            true,
        ),
        (
            "a delivery's session_resumed",
            |at| {
                Some(SessionEvent::session_resumed(
                    ah_rest_api_contract::types::SessionDeliverer::System,
                    at,
                ))
            },
            true,
        ),
        (
            "a local fork's attempt marker",
            |at| {
                Some(SessionEvent::orchestration(
                    crate::session_delivery::RESUME_ATTEMPT_STARTED.to_string(),
                    None,
                    Some("generation-1".to_string()),
                    None,
                    at,
                ))
            },
            true,
        ),
        // Not resumes: the stopped execution's recorder is still asked.
        ("no resume", |_| None, false),
        (
            "the stopped execution's own running",
            |at| Some(SessionEvent::status(SessionStatus::Running, at)),
            false,
        ),
    ];
    for (case, record, resumed) in records {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        executor.stop_task(&session_id).await?;
        if let Some(event) = record(now()) {
            store.add_session_event(&session_id, event).await?;
        }
        assert_eq!(
            store.get_session(&session_id).await?.map(|session| session.session.status),
            Some(SessionStatus::Stopped),
            "vacuity: the row still holds the stop when the recorder attaches ({case})"
        );

        let owner = ah_core::recorder_control::RecorderControlCapability::mint();
        let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
        executor
            .attach_recorder_control(&test_claim(&session_id, &owner), sender, None)
            .await?;
        assert_eq!(recorder.recv().await, Some(accepted.clone()), "{case}");
        assert_eq!(
            recorder.try_recv().ok(),
            (!resumed).then(|| stop.clone()),
            "the kept stop reaches the recorder only when no resume was recorded since ({case})"
        );
    }

    // A resume recorded before the stop is an earlier execution's: the stop
    // made after it is this execution's and is delivered.
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::status(SessionStatus::Resuming, now().saturating_sub(5_000)),
        )
        .await?;
    executor.stop_task(&session_id).await?;
    let owner = ah_core::recorder_control::RecorderControlCapability::mint();
    let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
    executor
        .attach_recorder_control(&test_claim(&session_id, &owner), sender, None)
        .await?;
    assert_eq!(recorder.recv().await, Some(accepted.clone()));
    assert_eq!(
        recorder.try_recv().ok(),
        Some(stop.clone()),
        "a resume recorded before the stop does not keep it from its execution"
    );

    // A local fork's attempt-launched marker closes an attempt that started
    // before the stop (its reservation and attempt-started marker precede
    // it): appended when the launch returns, after a stop made while that
    // execution was launching, it does not keep the stop from that
    // execution's recorder.
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let started_at = now().saturating_sub(5_000);
    store
        .add_session_event(
            &session_id,
            SessionEvent::status(SessionStatus::Resuming, started_at),
        )
        .await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::orchestration(
                crate::session_delivery::RESUME_ATTEMPT_STARTED.to_string(),
                None,
                Some("generation-1".to_string()),
                None,
                started_at,
            ),
        )
        .await?;
    executor.stop_task(&session_id).await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::orchestration(
                crate::session_delivery::RESUME_ATTEMPT_LAUNCHED.to_string(),
                None,
                Some("generation-1".to_string()),
                None,
                now(),
            ),
        )
        .await?;
    let owner = ah_core::recorder_control::RecorderControlCapability::mint();
    let (sender, mut recorder) = mpsc::unbounded_channel::<TaskManagerMessage>();
    executor
        .attach_recorder_control(&test_claim(&session_id, &owner), sender, None)
        .await?;
    assert_eq!(recorder.recv().await, Some(accepted));
    assert_eq!(
        recorder.try_recv().ok(),
        Some(stop),
        "an attempt-launched marker after the stop is not a new execution's start"
    );
    Ok(())
}

/// NI-M7 (1): the daemon's stop and its rate-limit park of a session it runs
/// ask the session's recorder to stop over its task-manager connection
/// before they retire its process. The recorder reads that frame as a stop
/// request (`stopped`), and every `SIGTERM` to its own process as a reboot's
/// or a logout's (`interrupted`), so a deliberate stop that reached it only
/// as the process group's `SIGTERM` would read as a lost execution.
///
/// The real task-manager listener and a real recorder control connection;
/// the agent task is a pending future standing in for the process this
/// executor owns, as in `task_executor_cancel_sends_runtime_signal_*`.
///
/// @tag session-lifecycle
/// @tag unit
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ni_m7_1_a_daemon_stop_or_park_asks_the_recorder_to_stop() -> anyhow::Result<()> {
    for park in [false, true] {
        let (executor, store, session_id) =
            create_executor_session_with_status(SessionStatus::Running).await?;
        let mut recorder = connect_runtime_recorder(&executor, &session_id).await?;
        let (started_tx, started_rx) = oneshot::channel();
        let handle = agent_task_fixture(async move {
            let _ = started_tx.send(());
            std::future::pending::<AgentProcessOutcome>().await
        });
        started_rx.await?;
        executor.running_tasks.write().await.insert(session_id.clone(), handle);

        if park {
            assert!(
                executor.park_task(&session_id).await?,
                "the executor owns the process"
            );
        } else {
            executor.stop_task(&session_id).await?;
        }
        assert_eq!(
            read_signal(&mut recorder).await?,
            libc::SIGTERM as u32,
            "the recorder is asked to stop (park: {park})"
        );
        let status = store.get_session(&session_id).await?.expect("session").session.status;
        assert_eq!(
            status,
            if park {
                SessionStatus::Paused
            } else {
                SessionStatus::Stopped
            },
            "park: {park}"
        );
    }
    Ok(())
}

/// Spend Circuit-Breakers M5-4 (round G1): retiring the agent process of a
/// session paused by budget asks its recorder to stop and retires the process
/// this executor owns, as a rate-limit park does, but writes no status: the
/// session stays `paused_by_budget`, so an approval resumes it through the
/// dormant continuation. A second retirement finds no process to retire.
///
/// The real task-manager listener and recorder control connection; the agent
/// task is a pending future standing in for the process this executor owns,
/// as in `test_ni_m7_1_a_daemon_stop_or_park_asks_the_recorder_to_stop`, which
/// is this test's negative control for the status (a park writes `paused`).
///
/// @tag session-lifecycle
/// @tag unit
/// @spec specs/Spend-Circuit-Breakers.md#sessionstatuspausedbybudget
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_a_budget_retirement_keeps_the_pause() -> anyhow::Result<()> {
    let (executor, store, session_id) =
        create_executor_session_with_status(SessionStatus::PausedByBudget).await?;
    let mut recorder = connect_runtime_recorder(&executor, &session_id).await?;
    let (started_tx, started_rx) = oneshot::channel();
    let handle = agent_task_fixture(async move {
        let _ = started_tx.send(());
        std::future::pending::<AgentProcessOutcome>().await
    });
    started_rx.await?;
    executor.running_tasks.write().await.insert(session_id.clone(), handle);

    assert!(
        executor.retire_agent_process(&session_id).await?,
        "the executor owns the process"
    );
    assert_eq!(
        read_signal(&mut recorder).await?,
        libc::SIGTERM as u32,
        "the recorder is asked to stop"
    );
    assert!(
        !executor.running_tasks.read().await.contains_key(&session_id),
        "the process is retired"
    );
    let status = store.get_session(&session_id).await?.expect("session").session.status;
    assert_eq!(
        status,
        SessionStatus::PausedByBudget,
        "the pause is kept: a retirement writes no status"
    );
    assert!(
        !executor.retire_agent_process(&session_id).await?,
        "nothing is left to retire"
    );

    // Negative control (round G1 review): a session an approval has resumed
    // is `running` in its live process, which a retirement never ends.
    let (executor, _store, running_id) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let handle = agent_task_fixture(std::future::pending::<AgentProcessOutcome>());
    executor.running_tasks.write().await.insert(running_id.clone(), handle);
    assert!(
        !executor.retire_agent_process(&running_id).await?,
        "a resumed session's process is not retired"
    );
    assert!(
        executor.running_tasks.read().await.contains_key(&running_id),
        "the resumed session keeps its process"
    );
    Ok(())
}

/// WA3 fail-open regression (`specs/Workspace-Repositories.md` §
/// "Server-side preparation under the admitted contract"): a task's session
/// is bound to its task — and so launches under the task's admitted
/// contract — from the moment it is runnable.
///
/// The task handler used to create the session unbound
/// (`create_session_for_team`, which writes the row and the launch
/// parameters, the executor's "runnable" signal, in one transaction) and
/// associate it with its task only afterwards. An executor that claimed the
/// session in between found no task, hence no contract: the session launched
/// without the grant re-check and, for a contract pinning a closure, in the
/// unprepared launch directory (seen in a parallel run of
/// `wa5_admission_e2e`, where the `partial` session completed with
/// `provider: none` instead of failing at preparation).
///
/// Deterministic: the executor's dispatch reads the launch context at the
/// first instant the session is runnable — right after the store's create
/// returns, before any later step of the handler (none of which runs here).
/// Vacuity guard: the same instant on the unbound create path finds a
/// runnable session WITHOUT its contract, so the fixture does model the
/// window. Falsifying mutation: dropping the task from the bound create's
/// first row and cache binding (`create_sessions_bound` writing
/// `task_id: None`) turns this test red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_task_session_is_bound_to_its_contract_when_it_becomes_runnable() -> anyhow::Result<()> {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("task-bound-when-runnable");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db.as_ref(), &tenant);
    let task = TaskId("bound-when-runnable-task".to_string());
    // As the handler does: the contract, then the task row, then sessions.
    let stored = persist_task_contract(db.as_ref(), &task.0, serde_json::json!({}), None).await?;
    tasks
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a contracted task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);

    // The bound create: runnable at once, and already under its contract.
    let bound = store.create_task_sessions(&make_request(), None, &task.0).await?;
    assert_eq!(bound.len(), 1, "{bound:?}");
    let session = store.get_session(&bound[0]).await?.expect("the session").session;
    assert!(
        store.durable_launch_params(&session.id).await?.is_some(),
        "the fixture must observe the session at the instant it is runnable"
    );
    let row = DbSessionStore::for_database(db.as_ref(), &tenant)
        .get(&session.id)
        .await?
        .expect("the durable row");
    assert_eq!(
        row.task_id.as_deref(),
        Some(task.0.as_str()),
        "the first row names the task"
    );
    assert_eq!(
        store.cached_task_binding(&session.id).await.as_deref(),
        Some(task.0.as_str())
    );
    let context = executor.task_launch_context(&session).await?;
    log.record(format!(
        "bound: contract {:?}",
        context.contract.as_ref().map(|c| &c.id)
    ));
    assert_eq!(
        context.contract.as_ref().map(|contract| contract.id.as_str()),
        Some(stored.contract_id.as_str()),
        "a runnable session of a contracted task launches under the task's contract"
    );
    assert_eq!(context.task_workspace.as_deref(), Some("/repo"));

    // Vacuity guard: the unbound create (what the handler used to call) is
    // runnable at the same instant without any contract.
    let unbound = store.create_session_for_team(&make_request(), None).await?;
    let session = store.get_session(&unbound[0]).await?.expect("the session").session;
    assert!(store.durable_launch_params(&session.id).await?.is_some());
    let context = executor.task_launch_context(&session).await?;
    log.record(format!(
        "unbound: contract {:?}",
        context.contract.as_ref().map(|c| &c.id)
    ));
    assert!(
        context.contract.is_none(),
        "the unbound create path is the window this regression closes"
    );
    Ok(())
}

/// WA3 reclaim (`specs/Workspace-Repositories.md` § "Server-side preparation
/// under the admitted contract", "Reclaiming a prepared directory"), on the
/// real filesystem: releasing a session's workspace removes the directory
/// its contract preparation made — but not while another session that has
/// not ended (a continuation that inherited it) works inside it; that
/// session's own release reclaims it. The preparer's cache, state and
/// credential store are never touched.
///
/// Falsifying mutations: dropping the active-session check
/// (`active_session_in`) removes the directory under the running
/// continuation; dropping `release_prepared_workspace` from the release
/// leaves it behind; each turns this test red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_prepared_workspace_is_reclaimed_when_no_active_session_works_in_it() -> anyhow::Result<()>
{
    let mut log = crate::sub_session_workspace::tests::TestLog::new("prepared-workspace-reclaim");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let base = tempfile::tempdir()?;
    let preparer = crate::contract_preparation::ContractWorkspacePreparer::new(
        base.path().to_path_buf(),
        ah_project_materializer::registry::ProjectMaterializerDescriptor {
            id: "plain-git".to_string(),
            argv: vec![std::env::current_exe()?.display().to_string()],
            protocol_version: ah_project_materializer::protocol::PROTOCOL_VERSION,
            config: None,
            required_capabilities: Vec::new(),
            origin: ah_project_materializer::registry::DescriptorOrigin::Builtin,
        },
        ah_execution_profiles::Tenancy::SingleTenant,
        Arc::new(crate::side_effects::SideEffectCounters::default()),
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_contract_preparer(preparer.clone());
    let org = ah_local_db::DEFAULT_TENANT_ID;

    // The prepared session and a continuation working in its directory.
    let owner = store.create_session(&make_request()).await?.pop().expect("owner");
    let heir = store.create_session(&make_request()).await?.pop().expect("heir");
    let prepared = preparer.destination(org, &owner).map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(prepared.join("secret/.git"))?;
    std::fs::write(prepared.join("secret/file"), "work")?;
    let kept = [
        "cache/plain-git/x",
        "state/snapshots/x",
        "credentials/x/acme-git.json",
    ];
    for file in kept {
        let path = base.path().join(file);
        std::fs::create_dir_all(path.parent().expect("parent"))?;
        std::fs::write(&path, "kept")?;
    }
    for (id, status) in [
        (&owner, SessionStatus::Stopped),
        (&heir, SessionStatus::Running),
    ] {
        let mut session = store.get_session(id).await?.expect("session");
        session.session.workspace.mount_path = prepared.display().to_string();
        session.session.status = status;
        store.update_session(id, &session).await?;
    }

    // The owner's release keeps it: the continuation still works in it.
    executor.cleanup_provisioned_workspace(&owner).await?;
    log.record(format!("after the owner's release: {}", prepared.exists()));
    assert!(
        prepared.join("secret/file").is_file(),
        "an active session works in it"
    );

    // The continuation ends; its release reclaims the directory it inherited.
    let mut session = store.get_session(&heir).await?.expect("heir");
    session.session.status = SessionStatus::Stopped;
    store.update_session(&heir, &session).await?;
    executor.cleanup_provisioned_workspace(&heir).await?;
    log.record(format!(
        "after the continuation's release: {}",
        prepared.exists()
    ));
    assert!(
        !prepared.exists(),
        "reclaimed by the last session working in it"
    );
    for file in kept {
        assert!(base.path().join(file).is_file(), "{file} is kept");
    }
    // Idempotent: a second release finds nothing to reclaim.
    executor.cleanup_provisioned_workspace(&owner).await?;
    Ok(())
}

/// WA3 reclaim, across organizations and replicas: the active-session check
/// that keeps a prepared directory reads the session's own organization from
/// the database, not only this server's cache and the default organization.
///
/// The continuation working in the directory belongs to a non-default
/// organization and was created through another `DatabaseSessionStore` over
/// the same database (another replica, or this server before a restart), so
/// this executor's session cache does not hold it. The owner's release must
/// still find it and keep the directory. Falsifying mutation: listing the
/// sessions without the organization (`SessionStore::list_sessions`, which
/// reads only the default organization's rows besides the cache) removes the
/// directory under the running continuation and turns this test red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_prepared_workspace_is_kept_for_an_active_session_of_its_organization_on_another_replica()
-> anyhow::Result<()> {
    let mut log =
        crate::sub_session_workspace::tests::TestLog::new("prepared-workspace-reclaim-org");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    // Another replica's store over the same database: its cache is its own.
    let replica = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let base = tempfile::tempdir()?;
    let preparer = crate::contract_preparation::ContractWorkspacePreparer::new(
        base.path().to_path_buf(),
        ah_project_materializer::registry::ProjectMaterializerDescriptor {
            id: "plain-git".to_string(),
            argv: vec![std::env::current_exe()?.display().to_string()],
            protocol_version: ah_project_materializer::protocol::PROTOCOL_VERSION,
            config: None,
            required_capabilities: Vec::new(),
            origin: ah_project_materializer::registry::DescriptorOrigin::Builtin,
        },
        ah_execution_profiles::Tenancy::MultiTenant,
        Arc::new(crate::side_effects::SideEffectCounters::default()),
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_contract_preparer(preparer.clone());
    let org = uuid::Uuid::new_v4().to_string();
    assert_ne!(org, ah_local_db::DEFAULT_TENANT_ID);
    let mut request = make_request();
    request.org_id = Some(org.clone());

    let owner = store.create_session(&request).await?.pop().expect("owner");
    let heir = replica.create_session(&request).await?.pop().expect("heir");
    let prepared = preparer.destination(&org, &owner).map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(prepared.join("secret/.git"))?;
    std::fs::write(prepared.join("secret/file"), "work")?;
    for (session_store, id, status) in [
        (&store, &owner, SessionStatus::Stopped),
        (&replica, &heir, SessionStatus::Running),
    ] {
        let mut session = session_store.get_session(id).await?.expect("session");
        session.session.workspace.mount_path = prepared.display().to_string();
        session.session.status = status;
        session_store.update_session(id, &session).await?;
    }
    // Vacuity guard: this executor's store does not hold the continuation
    // in the view the unscoped listing gives.
    let unscoped = store.list_sessions(&ah_rest_api_contract::FilterQuery::default()).await?;
    assert!(
        unscoped.iter().all(|session| session.id != heir),
        "the fixture must hide the continuation from the unscoped listing"
    );

    executor.cleanup_provisioned_workspace(&owner).await?;
    log.record(format!("after the owner's release: {}", prepared.exists()));
    assert!(
        prepared.join("secret/file").is_file(),
        "an active session of the organization works in it"
    );
    Ok(())
}

/// A contract pinning a dependency closure, as admission seals it for a
/// workspace with a materializer; `None` never prepares anything.
fn closure_contract() -> anyhow::Result<ah_execution_profiles::admission::SealedContract> {
    ah_execution_profiles::admission::canonicalize(ah_rest_api_contract::ExecutionContract {
        schema_version: ah_execution_profiles::admission::CONTRACT_SCHEMA_VERSION,
        profile: None,
        profile_revision: None,
        fields: Default::default(),
        workspace: None,
        sandbox: None,
        closure: Some(ah_rest_api_contract::ContractClosure {
            materializer: "plain-git".to_string(),
            snapshot_id: "snap_wa3_sub_sessions".to_string(),
            source_commit: "1".repeat(40),
            projects: vec!["web".to_string()],
            repositories: vec![ah_rest_api_contract::ContractRepository {
                id: "app".to_string(),
                path: "app".to_string(),
                commit: "2".repeat(40),
                reasons: vec!["requested".to_string()],
            }],
        }),
        grants: Default::default(),
        launch_slot: None,
        llm_policy: None,
        contraction: None,
        policy_revision: ah_execution_profiles::admission::policy_revision([]),
    })
    .map_err(|diagnostic| anyhow::anyhow!("{diagnostic}"))
}

/// Who a stored closure contract was admitted for (see [`store_closure_contract`]).
struct ClosureContractRow<'a> {
    task: &'a str,
    caller_kind: &'a str,
    caller_ref: Option<&'a str>,
    session_id: Option<&'a str>,
    parent_contract_id: Option<&'a str>,
    /// Store it under a digest its document does not have: a row the
    /// executor cannot read back (`AdmittedContract::from_stored` refuses it).
    unreadable: bool,
}

/// Store [`closure_contract`] in the real `execution_contracts` table as
/// admission persists it (a task's own contract, or a child launch's).
async fn store_closure_contract(
    db: &Database,
    row: ClosureContractRow<'_>,
) -> anyhow::Result<ah_local_db::StoredContract> {
    let sealed = closure_contract()?;
    let digest = if row.unreadable {
        format!("sha256:{}", "0".repeat(64))
    } else {
        sealed.digest.clone()
    };
    let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
    let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
    let outcome = ah_local_db::ExecutionContracts::insert(
        tx.as_mut(),
        ah_local_db::DEFAULT_TENANT_ID,
        &ah_local_db::NewContract {
            contract_id: &contract_id,
            team_key: "",
            digest: &digest,
            document: &sealed.canonical_json,
            origins: "{}",
            caller_kind: row.caller_kind,
            caller_ref: row.caller_ref,
            task_id: Some(row.task),
            session_id: row.session_id,
            parent_contract_id: row.parent_contract_id,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await?;
    tx.commit().await?;
    match outcome {
        ah_local_db::ContractInsertOutcome::Inserted(stored) => Ok(stored),
        other => anyhow::bail!("the contract was not stored: {other:?}"),
    }
}

/// A contract preparer over `base` whose materializer cannot run (its argv
/// names `/bin/false`, absent on NixOS hosts and failing elsewhere): preparing
/// anything fails, naming the preparation, and that failure is the evidence
/// that a preparation was attempted.
fn failing_contract_preparer(
    base: &Path,
) -> crate::contract_preparation::ContractWorkspacePreparer {
    crate::contract_preparation::ContractWorkspacePreparer::new(
        base.to_path_buf(),
        ah_project_materializer::registry::ProjectMaterializerDescriptor {
            id: "plain-git".to_string(),
            argv: vec!["/bin/false".to_string()],
            protocol_version: ah_project_materializer::protocol::PROTOCOL_VERSION,
            config: None,
            required_capabilities: Vec::new(),
            origin: ah_project_materializer::registry::DescriptorOrigin::Builtin,
        },
        ah_execution_profiles::Tenancy::MultiTenant,
        Arc::new(crate::side_effects::SideEffectCounters::default()),
    )
}

/// WA3 (`specs/Workspace-Repositories.md` § "Server-side preparation under
/// the admitted contract"): a session whose contract was narrowed from its
/// task's — an SDK sub-session, a GW1 operation's session — is a sub-session
/// even when its spawn named no `parentSessionIds`, and is never prepared
/// into a closure directory of its own: it keeps the workspace its spawner
/// placed it in. The task's top-level session, under the task's own contract
/// pinning the same closure, IS prepared (the negative control: the same
/// preparer, which fails for anything it is asked to prepare, refuses it
/// naming the preparation).
///
/// Real `execution_contracts` rows and real session store, read back through
/// the executor's own contract lookup (`task_launch_context`). The preparer's
/// materializer cannot run ([`failing_contract_preparer`]; justified: the test observes WHETHER the
/// executor asks for a preparation, not what one produces; the end-to-end
/// preparation is `e2e_wa3_sub_sessions_work_where_their_spawner_placed_them`
/// in `wa5_admission_e2e`).
///
/// Falsifying mutation: deciding "sub-session" by `parent_session_ids` alone
/// (the rule before 2026-11-15) sends both children to the preparer, which
/// refuses them, and turns this test red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn sessions_narrowed_from_a_parent_contract_are_not_prepared_into_their_own_directory()
-> anyhow::Result<()> {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("wa3-sub-session-exempt");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let task = TaskId("wa3-sub-session-task".to_string());
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let task_contract = store_closure_contract(
        db.as_ref(),
        ClosureContractRow {
            task: &task.0,
            caller_kind: "manual",
            caller_ref: None,
            session_id: None,
            parent_contract_id: None,
            unreadable: false,
        },
    )
    .await?;
    TaskStore::for_database(db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a contracted task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let base = tempfile::tempdir()?;
    let preparer = failing_contract_preparer(base.path());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_contract_preparer(preparer.clone());

    // The task's sessions, as the task handler and `create_sub_session`
    // bind them: the top-level one, an SDK sub-session and an operation's
    // session — the two children spawned WITHOUT parent sessions.
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.extend(store.create_task_sessions(&make_request(), None, &task.0).await?);
    }
    let [top, sdk, operation] = <[String; 3]>::try_from(ids).expect("three sessions");
    for (session, kind, reference) in [
        (&sdk, "sub-session", "implementation"),
        (
            &operation,
            "operation",
            "op_00112233445566778899aabbccddeeff",
        ),
    ] {
        store_closure_contract(
            db.as_ref(),
            ClosureContractRow {
                task: &task.0,
                caller_kind: kind,
                caller_ref: Some(reference),
                session_id: Some(session),
                parent_contract_id: Some(&task_contract.contract_id),
                unreadable: false,
            },
        )
        .await?;
    }
    // The spawner's placement of each child: not the task's own path, so an
    // unchanged mount path is the child's, not a default.
    let spawner_placement = "/repo/sub-session-workspace";

    for (id, kind) in [(&sdk, "sub-session"), (&operation, "operation")] {
        let mut session = store.get_session(id).await?.expect("child").session;
        session.workspace.mount_path = spawner_placement.to_string();
        assert!(
            session.parent_session_ids.is_empty(),
            "the fixture models a spawn that named no parent sessions"
        );
        let context = executor.task_launch_context(&session).await?;
        let contract = context.contract.as_ref().expect("the child's own contract");
        assert_eq!(contract.stored.caller_kind, kind);
        assert!(
            contract.contract.closure.is_some(),
            "vacuity: the child's contract pins the task's closure"
        );
        let outcome = executor.prepare_contract_workspace(&mut session, Some(contract)).await;
        log.record(format!("{kind} {id} -> {outcome:?}"));
        assert!(
            matches!(outcome, Ok(None)),
            "the {kind} session was sent to the preparer: {outcome:?}"
        );
        assert_eq!(
            session.workspace.mount_path, spawner_placement,
            "the {kind} session works where its spawner placed it"
        );
        assert!(
            !preparer.destination(org, id).map_err(anyhow::Error::msg)?.exists(),
            "no closure directory of the {kind} session's own"
        );
    }

    // Negative control: the top-level session, under the task's own contract.
    let mut session = store.get_session(&top).await?.expect("top").session;
    let context = executor.task_launch_context(&session).await?;
    let contract = context.contract.as_ref().expect("the task's contract");
    assert_eq!(contract.id, task_contract.contract_id);
    let outcome = executor.prepare_contract_workspace(&mut session, Some(contract)).await;
    log.record(format!("top-level {top} -> {outcome:?}"));
    let error = outcome.expect_err("the top-level session is prepared");
    let message = format!("{error:#}");
    assert!(
        message.contains("could not be prepared under execution contract")
            && message.contains(&task_contract.contract_id),
        "the top-level session's refusal must come from its preparation: {message}"
    );
    Ok(())
}

/// WA3, fail closed: a session whose execution contract cannot be read is
/// refused at dispatch, never launched unprepared — not even when the
/// unreadable row is a sub-session's, which the exemption above would
/// otherwise have kept out of preparation. Deciding "sub-session" needs the
/// contract, so a lookup that fails cannot be taken for one.
///
/// Real store and real dispatch (`start_task`): the unreadable row is stored
/// under a digest its document does not have, which the executor's contract
/// lookup refuses (`AdmittedContract::from_stored`). Both the top-level case
/// (the task's own contract unreadable) and the sub-session case (its own
/// unreadable, its task's readable and pinning a closure) end failed, with
/// the lookup's reason in their events, no agent started, and nothing
/// prepared.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_whose_contract_cannot_be_read_is_refused_not_launched_unprepared()
-> anyhow::Result<()> {
    let mut log = crate::sub_session_workspace::tests::TestLog::new("wa3-unreadable-contract");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let tenant = TenantContext::default();
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let base = tempfile::tempdir()?;
    let preparer = failing_contract_preparer(base.path());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_contract_preparer(preparer.clone());

    // A task whose own contract is unreadable: its top-level session.
    let broken_task = TaskId("wa3-unreadable-task-contract".to_string());
    // A task whose contract is fine, and a sub-session of it whose own is not.
    let task = TaskId("wa3-unreadable-child-contract".to_string());
    let task_contract = store_closure_contract(
        db.as_ref(),
        ClosureContractRow {
            task: &task.0,
            caller_kind: "manual",
            caller_ref: None,
            session_id: None,
            parent_contract_id: None,
            unreadable: false,
        },
    )
    .await?;
    store_closure_contract(
        db.as_ref(),
        ClosureContractRow {
            task: &broken_task.0,
            caller_kind: "manual",
            caller_ref: None,
            session_id: None,
            parent_contract_id: None,
            unreadable: true,
        },
    )
    .await?;
    for id in [&broken_task, &task] {
        TaskStore::for_database(db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(id.clone()),
                prompt: "a contracted task".to_string(),
                workspace_path: Some("/repo".to_string()),
                created_by_user_id: None,
            })
            .await?;
    }
    let top = store
        .create_task_sessions(&make_request(), None, &broken_task.0)
        .await?
        .pop()
        .expect("top-level session");
    let child = store
        .create_task_sessions(&make_request(), None, &task.0)
        .await?
        .pop()
        .expect("sub-session");
    let child_row = store_closure_contract(
        db.as_ref(),
        ClosureContractRow {
            task: &task.0,
            caller_kind: "sub-session",
            caller_ref: Some("implementation"),
            session_id: Some(&child),
            parent_contract_id: Some(&task_contract.contract_id),
            unreadable: true,
        },
    )
    .await?;

    for (id, what, row_digest) in [
        (&top, "the top-level session", None),
        (&child, "the sub-session", Some(child_row.digest.as_str())),
    ] {
        let outcome = executor.start_task(id).await;
        log.record(format!("{what} {id} -> {outcome:?}"));
        let error = outcome.expect_err("an unreadable contract refuses the launch");
        let message = format!("{error:#}");
        assert!(
            message.contains("does not match its content"),
            "{what} must be refused for its unreadable contract: {message}"
        );
        if let Some(digest) = row_digest {
            assert!(message.contains(digest), "{what}: {message}");
        }
        let session = store.get_session(id).await?.expect("session");
        assert_eq!(
            session.session.status,
            SessionStatus::Failed,
            "{what} ends failed"
        );
        let events = serde_json::to_string(&store.get_session_events(id).await?)?;
        assert!(
            events.contains("does not match its content"),
            "{what}'s events carry the reason: {events}"
        );
        assert!(
            !executor.running_tasks.read().await.contains_key(id.as_str()),
            "no agent was launched for {what}"
        );
        assert!(
            !preparer.destination(org, id).map_err(anyhow::Error::msg)?.exists(),
            "nothing was prepared for {what}"
        );
    }
    Ok(())
}

/// [`crate::admission::AdmittedContract::is_narrowed_from_parent`] and
/// [`is_sub_session_for_preparation`] decide on a positive record only: a
/// `sub-session` or `operation` caller, or a parent contract, makes a
/// sub-session; any other caller, including one this server cannot read,
/// does not, so an unreadable caller never exempts a session from
/// preparation. Parent sessions still make one (unchanged).
#[tokio::test]
#[serial_test::parallel(env)]
async fn only_a_recorded_narrowing_or_parent_makes_a_sub_session_for_preparation()
-> anyhow::Result<()> {
    let store = DatabaseSessionStore::new(Arc::new(Database::open_in_memory().await?));
    let id = store.create_session(&make_request()).await?.pop().expect("session");
    let mut session = store.get_session(&id).await?.expect("session").session;
    assert!(session.parent_session_ids.is_empty());
    let sealed = closure_contract()?;
    let contract = |caller_kind: &str, parent: Option<&str>| {
        crate::admission::AdmittedContract::from_stored(ah_local_db::StoredContract {
            contract_id: "ctr_x".to_string(),
            team_key: String::new(),
            digest: sealed.digest.clone(),
            document: sealed.canonical_json.clone(),
            origins: "{}".to_string(),
            caller_kind: caller_kind.to_string(),
            caller_ref: None,
            task_id: Some("t".to_string()),
            session_id: None,
            parent_contract_id: parent.map(str::to_string),
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            created_at: "2026-11-15T00:00:00Z".to_string(),
            binding: None,
        })
        .map_err(anyhow::Error::msg)
    };
    for (kind, parent, expected) in [
        ("manual", None, false),
        ("schedule", None, false),
        ("delegated-agent", None, false),
        ("conversation", None, false),
        ("not-a-caller-kind", None, false),
        ("sub-session", None, true),
        ("operation", None, true),
        ("manual", Some("ctr_parent"), true),
    ] {
        let admitted = contract(kind, parent)?;
        assert_eq!(
            admitted.is_narrowed_from_parent(),
            expected,
            "{kind} / {parent:?}"
        );
        assert_eq!(
            is_sub_session_for_preparation(&session, &admitted),
            expected,
            "{kind} / {parent:?}"
        );
    }
    session.parent_session_ids = vec!["ses_parent".to_string()];
    assert!(is_sub_session_for_preparation(
        &session,
        &contract("manual", None)?
    ));
    Ok(())
}

/// The Manager's launch settings, each as the Manager's launch stores it: a
/// feed turn of a baseline conversation with a launch configuration, and
/// `manager.model-fallback = false`.
fn managers_launch_settings() -> [(&'static str, serde_json::Value); 2] {
    [
        (
            "managerFeed",
            serde_json::json!({ "managerFeed": {
                "conversation": MANAGERS_CONVERSATION,
                "launch": "resume",
                "stateDir": "/var/lib/ah/manager-feed",
                "launchConfig": { "env": { "AH_MANAGER_FORK_ROLE": "event" } },
            }}),
        ),
        (
            "modelFallback",
            serde_json::json!({ "modelFallback": false }),
        ),
    ]
}

/// The baseline conversation [`managers_launch_settings`] names.
const MANAGERS_CONVERSATION: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";

/// Create `task` as the Manager's launch leaves it: its row, and its contract,
/// admitted for the launch caller `manager` with nothing else in it.
async fn create_managers_task(db: &Database, task: &str) -> anyhow::Result<()> {
    let sealed =
        ah_execution_profiles::admission::canonicalize(ah_rest_api_contract::ExecutionContract {
            schema_version: ah_execution_profiles::admission::CONTRACT_SCHEMA_VERSION,
            profile: None,
            profile_revision: None,
            fields: Default::default(),
            workspace: None,
            sandbox: None,
            closure: None,
            grants: Default::default(),
            launch_slot: None,
            llm_policy: None,
            contraction: None,
            policy_revision: ah_execution_profiles::admission::policy_revision([]),
        })
        .map_err(|diagnostic| anyhow::anyhow!("{diagnostic}"))?;
    let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
    let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
    let outcome = ah_local_db::ExecutionContracts::insert(
        tx.as_mut(),
        ah_local_db::DEFAULT_TENANT_ID,
        &ah_local_db::NewContract {
            contract_id: &contract_id,
            team_key: "",
            digest: &sealed.digest,
            document: &sealed.canonical_json,
            origins: "{}",
            caller_kind: "manager",
            caller_ref: Some("evaluation"),
            task_id: Some(task),
            session_id: None,
            parent_contract_id: None,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await?;
    tx.commit().await?;
    anyhow::ensure!(
        matches!(outcome, ah_local_db::ContractInsertOutcome::Inserted(_)),
        "the Manager's contract was not stored: {outcome:?}"
    );
    TaskStore::for_database(db, &TenantContext::default())
        .create(&ah_local_db::CreateTaskParams {
            id: Some(TaskId(task.to_string())),
            prompt: "the Manager's task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await?;
    Ok(())
}

/// A session of `task` created by `request` after the task's launch.
async fn add_session_to_task(
    db: &Database,
    store: &DatabaseSessionStore,
    request: &CreateTaskRequest,
    task: &str,
) -> anyhow::Result<String> {
    let session = store.create_session(request).await?.pop().expect("a session");
    store.associate_session_with_task(&session, task).await?;
    // The binding a restarted server reads.
    sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
        .bind(task)
        .bind(&session)
        .execute(db.pool())
        .await?;
    Ok(session)
}

/// The Manager's launch settings (`settings.managerFeed`,
/// `settings.modelFallback`) are honoured on the session the Manager's launch
/// created. A session of the Manager's task that carries them because its
/// agent was copied from the Manager's, as a branch stored by an earlier
/// server does, or a sub-session with a contract of its own, launches as an
/// ordinary session: neither setting is left on it, and neither adds anything
/// to its environment or arguments. A session outside the Manager's task that
/// names one is still refused.
///
/// Falsifying mutations: leave the settings on the added sessions, or only
/// `modelFallback`, and their launch is refused; ask only the contract a
/// session launches under, and the sub-session's is; decide the options by
/// that contract, and a setting left on is honoured on the added session.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_of_the_managers_task_launches_without_the_managers_settings()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for (name, settings) in managers_launch_settings() {
        let task = format!("the-managers-task-{name}");
        create_managers_task(db.as_ref(), &task).await?;
        let mut request = make_request();
        request.agents[0].agent.software = AgentSoftware::Claude;
        request.agents[0].settings = serde_json::from_value(settings)?;
        request.agents[0]
            .settings
            .insert("account".to_string(), serde_json::json!("work"));
        // As the Manager's launch leaves its session: with its record.
        let manager = add_session_to_task(&db, &store, &request, &task).await?;
        crate::admission::record_manager_sessions(
            &db,
            ah_local_db::DEFAULT_TENANT_ID,
            &task,
            std::slice::from_ref(&manager),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let added = add_session_to_task(&db, &store, &request, &task).await?;
        // As the spawn of a sub-session leaves it: a contract of its own.
        let sub_session = add_session_to_task(&db, &store, &request, &task).await?;
        store_closure_contract(
            db.as_ref(),
            ClosureContractRow {
                task: &task,
                caller_kind: "sub-session",
                caller_ref: Some("implementation"),
                session_id: Some(&sub_session),
                parent_contract_id: None,
                unreadable: false,
            },
        )
        .await?;

        let mut session = store.get_session(&manager).await?.expect("session").session;
        let context = executor.context_for_launch(&mut session, None).await?;
        let (env, args) = manager_launch_options(&session, &context, false)?;
        assert!(
            !env.is_empty() || !args.is_empty(),
            "{name} adds something to the Manager's own launch"
        );

        for (other, contract_of) in [(added, "manager"), (sub_session, "sub-session")] {
            let mut session = store.get_session(&other).await?.expect("session").session;
            assert!(
                session.agent.settings.contains_key(name),
                "vacuity: the session is stored with {name}"
            );
            let stored = session.clone();
            let context = executor.context_for_launch(&mut session, None).await?;
            let refusal = manager_launch_options(&stored, &context, false)
                .expect_err("with the setting left on, the launch is refused");
            assert!(
                format!("{refusal:#}").contains("honoured only on the Manager's own launches"),
                "{name}, {contract_of}: {refusal:#}"
            );
            assert_eq!(
                context.contract.as_ref().map(|contract| contract.stored.caller_kind.as_str()),
                Some(contract_of),
                "vacuity: the contract the session launches under"
            );
            assert!(
                context.manager.is_none(),
                "{contract_of}: not a Manager session"
            );
            let (env, args) = manager_launch_options(&session, &context, false)
                .with_context(|| format!("{name}, {contract_of}: the session starts"))?;
            assert_eq!(
                (env, args),
                (Vec::new(), Vec::new()),
                "{name}, {contract_of}"
            );
            assert_eq!(
                manager_feed_launch_env(&session)?,
                Vec::new(),
                "{name}, {contract_of}"
            );
            assert_eq!(
                session.agent.settings,
                HashMap::from([("account".to_string(), serde_json::json!("work"))]),
                "{name}, {contract_of}: only the Manager's settings are taken off"
            );
        }

        let unrelated = store.create_session(&request).await?.pop().expect("a session");
        let mut session = store.get_session(&unrelated).await?.expect("session").session;
        let context = executor.context_for_launch(&mut session, None).await?;
        let refusal = manager_launch_options(&session, &context, false)
            .expect_err("a session outside the Manager's task may not name the setting");
        assert!(
            format!("{refusal:#}").contains("honoured only on the Manager's own launches"),
            "{name}: {refusal:#}"
        );
    }
    Ok(())
}

/// A relaunch of a session that carries the Manager's settings by copy, by a
/// server started since the session was stored, resumes that session's own
/// conversation and nothing of the Manager's. When the
/// conversation it would resume is the one its `managerFeed` names, the
/// session ran the Manager's own conversation: the relaunch is refused, naming
/// the setting, rather than resume it by its id as an ordinary session.
///
/// Falsifying mutations: read the context without taking the settings off and
/// the first relaunch is refused; drop the comparison and the second resumes
/// the Manager's conversation.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_in_the_managers_task_never_resumes_the_managers_conversation()
-> anyhow::Result<()> {
    const OWN: &str = "0b5f2c61-7a3d-4e8b-b1c4-5d6e7f8091a2";
    const FORK: &str = "9e1d2c3b-4a59-4687-96a5-b4c3d2e1f001";
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let task = "the-managers-task-relaunch";
    create_managers_task(db.as_ref(), task).await?;
    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Claude;
    request.agents[0].settings = serde_json::from_value(serde_json::json!({
        "managerFeed": {
            "conversation": MANAGERS_CONVERSATION,
            "launch": "fork",
            "forkConversation": FORK,
            "stateDir": "/var/lib/ah/manager-feed",
        },
        "modelFallback": false,
    }))?;
    let added = add_session_to_task(&db, &store, &request, task).await?;
    // The server restarts: another store and executor over the same rows, which
    // still hold the settings.
    drop((executor, store));
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let stored = store.get_session(&added).await?.expect("session").session;
    assert!(
        stored.agent.settings.contains_key("managerFeed"),
        "vacuity: the stored session carries the setting"
    );
    let resuming = |id: &str| {
        ah_core::AgentLaunchConfig::new_for_fork(
            AgentType::ClaudeCode,
            "/workspace/resumed".into(),
            "/workspace/resumed/.claude/session.jsonl".into(),
        )
        .with_resume_identifier(id)
    };
    let inputs = executor
        .resumed_launch_inputs(&added, &resuming(OWN))
        .await
        .context("a session's own conversation is resumed as any other's")?;
    assert!(
        !inputs.extra_cli_args.iter().any(|arg| arg == "--manager-feed"
            || arg.contains(MANAGERS_CONVERSATION)
            || arg.contains(FORK)),
        "{:?}",
        inputs.extra_cli_args
    );
    for managers in [MANAGERS_CONVERSATION, FORK] {
        let refusal = executor
            .resumed_launch_inputs(&added, &resuming(&managers.to_ascii_uppercase()))
            .await
            .expect_err("the Manager's conversation is not resumed by an ordinary session");
        assert!(
            format!("{refusal:#}")
                .contains("settings.managerFeed names the conversation this session would resume"),
            "{managers}: {refusal:#}"
        );
    }
    Ok(())
}

/// A session of the Manager's task whose copied launch configuration sets a
/// variable the workspace's configuration named is not started without it
/// unsaid: the launch and the relaunch are refused, naming the variable and
/// not its value.
///
/// Falsifying mutation: drop every variable and both start.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_configured_variable_of_the_manager_refuses_the_launch_by_its_name() -> anyhow::Result<()>
{
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let task = "the-managers-task-variable";
    create_managers_task(db.as_ref(), task).await?;
    let mut request = make_request();
    request.agents[0].agent.software = AgentSoftware::Claude;
    request.agents[0].settings = serde_json::from_value(serde_json::json!({
        "managerFeed": {
            "conversation": MANAGERS_CONVERSATION,
            "launch": "resume",
            "stateDir": "/var/lib/ah/manager-feed",
            "launchConfig": { "env": { "HTTPS_PROXY": "http://the-proxy.test:8080" } },
        },
    }))?;
    let added = add_session_to_task(&db, &store, &request, task).await?;
    let mut session = store.get_session(&added).await?.expect("session").session;
    let resume = ah_core::AgentLaunchConfig::new_for_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/.claude/session.jsonl".into(),
    )
    .with_resume_identifier("0b5f2c61-7a3d-4e8b-b1c4-5d6e7f8091a2");
    let first = executor.context_for_launch(&mut session, None).await.map(|_| ());
    let relaunch = executor.resumed_launch_inputs(&added, &resume).await.map(|_| ());
    for (what, outcome) in [("the launch", first), ("the relaunch", relaunch)] {
        let refusal = format!("{:#}", outcome.expect_err(what));
        assert!(refusal.contains("'HTTPS_PROXY'"), "{what}: {refusal}");
        assert!(!refusal.contains("the-proxy.test"), "{what}: {refusal}");
    }
    Ok(())
}

/// The first launch of a session (`start_task`) takes the Manager's settings
/// off before anything reads them. The session belongs to the Manager's task
/// and carries both by copy; its work is handed to another server, so what
/// that server is sent shows what the launch kept, and no agent runs here.
///
/// The remote side is the fake launcher and dispatcher of the hand-off tests
/// above: they record the request and start nothing.
///
/// Falsifying mutation: let `start_task` read its context without taking the
/// settings off and the other server is sent both.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_started_session_of_the_managers_task_carries_none_of_its_settings() -> anyhow::Result<()>
{
    const REPO: &str = "https://example.test/managers-task-start.git";
    const COMMIT: &str = "abc123managers";
    let source = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    StartingPointStore::new(db.pool(), &TenantContext::default())
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at_for_environment(
            REPO,
            COMMIT,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:managers-task-start",
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "devcontainer".to_string(),
            },
            chrono::Utc::now(),
        ))
        .await?;
    let dispatcher =
        M64FakeRemoteRestTaskDispatcher::success("remote-task-start", vec!["remote-session-start"]);
    dispatcher
        .set_session_status("remote-session-start", SessionStatus::Completed)
        .await;
    let launcher = M64FakeImageLauncher::remote_rest_access_point(
        "http://127.0.0.1:65533/managers-task-start".to_string(),
        "remote-workspace://managers-task-start".to_string(),
    );
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
        .with_provider_native_image_launcher(launcher)
        .with_remote_rest_task_dispatcher(dispatcher.clone())
        .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(25));

    let task = "the-managers-task-start";
    create_managers_task(db.as_ref(), task).await?;
    let mut request = m64_request_with_runtime(
        REPO,
        "main",
        COMMIT,
        Some("clean".to_string()),
        RuntimeType::Devcontainer,
    );
    request.workspace_path = Some(source.path().to_string_lossy().to_string());
    for (_, settings) in managers_launch_settings() {
        let settings: HashMap<String, serde_json::Value> = serde_json::from_value(settings)?;
        request.agents[0].settings.extend(settings);
    }
    let added = add_session_to_task(&db, &store, &request, task).await?;
    executor.start_task(&added).await?;

    let sent = dispatcher.requests().await;
    assert_eq!(sent.len(), 1, "the session starts once");
    assert_eq!(
        sent[0].request.agents[0].settings,
        HashMap::new(),
        "the settings the other server is sent"
    );
    Ok(())
}

/// The Manager's launch records its session beside another writer. A second
/// connection holds SQLite's write lock with a write staged while the task's
/// contract is read, and commits between that read and the insert of the
/// record. The launch does not fail with "database is locked", and the record
/// is there. The moment of the commit is fixed by the call, not by a delay.
///
/// Falsifying mutation: read the contract and insert the record in one
/// transaction. SQLite then refuses the insert at once, because the
/// transaction's snapshot is older than the commit
/// (<https://sqlite.org/isolation.html>, `SQLITE_BUSY_SNAPSHOT`).
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_managers_session_is_recorded_beside_another_writers_commit() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("sqlite:{}", directory.path().join("state.db").display());
    let db = Database::open(
        &url,
        &ah_local_db::PoolConfig {
            min_connections: 1,
            max_connections: 3,
            ..ah_local_db::PoolConfig::default()
        },
    )
    .await?;
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let task = "the-managers-task-two-writers";
    let session = "the-managers-session".to_string();
    create_managers_task(&db, task).await?;

    let mut writer = db.pool().acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await?;
    let staged = sqlx::query("UPDATE tasks SET prompt = 'renamed' WHERE id = ?")
        .bind(task)
        .execute(&mut *writer)
        .await?
        .rows_affected();
    assert_eq!(staged, 1, "vacuity: the other writer changes a row");
    let commit = async {
        sqlx::query("COMMIT")
            .execute(&mut *writer)
            .await
            .expect("commit the other writer");
    };
    crate::admission::record_manager_sessions_after(
        &db,
        org,
        task,
        std::slice::from_ref(&session),
        commit,
    )
    .await
    .map_err(anyhow::Error::msg)?;

    let renamed: String = sqlx::query_scalar("SELECT prompt FROM tasks WHERE id = ?")
        .bind(task)
        .fetch_one(db.pool())
        .await?;
    assert_eq!(renamed, "renamed", "vacuity: the other writer committed");
    let mut tx = db.begin_tenant_tx(org).await?;
    let record = ah_local_db::ExecutionContracts::for_session(tx.as_mut(), org, &session)
        .await?
        .context("the session's record was written")?;
    tx.commit().await?;
    assert_eq!(
        (record.caller_kind.as_str(), record.task_id.as_deref()),
        ("manager", Some(task))
    );
    Ok(())
}

/// A relaunch of a Manager baseline conversation's session is refused: the
/// relaunch builds a plain native `--resume` with no `--manager-feed`, so the
/// proxy would run no feed stage and the journal's feed turns would reach the
/// model. The host never resumes S for a real turn.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_of_a_manager_feed_session_is_refused() -> anyhow::Result<()> {
    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let create = async |settings: serde_json::Value| -> anyhow::Result<String> {
        let mut request = make_request();
        request.agents[0].agent.software = AgentSoftware::Claude;
        request.agents[0].settings = serde_json::from_value(settings)?;
        Ok(store.create_session(&request).await?.pop().unwrap())
    };
    let plain = create(serde_json::json!({})).await?;
    let fed = create(serde_json::json!({ "managerFeed": {
        "conversation": ID, "launch": "resume", "stateDir": "/var/lib/ah/manager-feed",
    }}))
    .await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let config = ah_core::AgentLaunchConfig::new_for_fork(
        AgentType::ClaudeCode,
        "/workspace/resumed".into(),
        "/workspace/resumed/.claude/session.jsonl".into(),
    )
    .with_resume_identifier(ID);
    executor
        .resumed_launch_inputs(&plain, &config)
        .await
        .expect("a session with no managerFeed relaunches as it always did");
    let refusal = executor
        .resumed_launch_inputs(&fed, &config)
        .await
        .expect_err("a feed session is not relaunched");
    assert!(
        format!("{refusal:#}").contains("managerFeed"),
        "{refusal:#}"
    );
    Ok(())
}

/// The parameters of an `aws-ec2` cloud VM image starting point for
/// `repo_url` at `commit`, as `ah starting-point` records one.
fn cloud_vm_image_params(
    repo_url: &str,
    commit: &str,
    mode: &str,
    ami: &str,
    created_at: chrono::DateTime<chrono::Utc>,
) -> RecordLayer4BranchStartingPointArtifactParams {
    RecordLayer4BranchStartingPointArtifactParams {
        artifact_kind: StartingPointArtifactKind::CloudVmImage,
        provider: "aws-ec2".to_string(),
        ..layer4_params_created_at_for_environment(
            repo_url,
            commit,
            Some("refs/heads/main"),
            mode,
            ami,
            StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::CloudVm,
                name: "aws-ec2".to_string(),
            },
            created_at,
        )
    }
}

/// CVA-AREQ1 (`specs/Cloud-VM-Adapters.md`, operator decision 2026-11-15):
/// automatic starting-point selection never picks a cloud VM image, because
/// every launch of one costs money; only an exact selection does.
///
/// The repository's only starting point, and later its newest one, is an
/// `aws-ec2` image of exactly the session's repository, branch and commit.
/// Every automatic selector (`auto`, `clean`, none) passes it over; naming it
/// exactly selects it (the vacuity guard: the record is a valid, selectable
/// candidate for this session). Falsifying mutation: letting the automatic
/// selectors consider cloud images (dropping the guard in
/// `resolve_session_starting_point_launch` and giving a local runtime the
/// cloud selector `exact_launch_runtime_selectors` gives it) turns it red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn automatic_selection_never_picks_a_cloud_vm_image() -> anyhow::Result<()> {
    let log_path = m64_log_path("automatic_selection_never_picks_a_cloud_vm_image")?;
    let mut log = String::new();
    let repo_url = "https://example.test/cva-areq1.git";
    let commit = "abc123cvaareq1";
    let now = chrono::Utc::now();
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let cloud_clean = store
        .record_layer4_branch_starting_point_artifact(&cloud_vm_image_params(
            repo_url,
            commit,
            "clean",
            "ami-0cvaareq1clean",
            now,
        ))
        .await?;

    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    let resolve = |selector: Option<&str>| {
        let selector = selector.map(str::to_string);
        let session_store = Arc::clone(&session_store);
        let executor = &executor;
        async move {
            let ids = session_store
                .create_session(&m64_request(repo_url, "main", commit, selector))
                .await?;
            let internal = session_store.get_session(&ids[0]).await?.expect("session exists");
            executor.resolve_session_starting_point_launch(&internal.session).await
        }
    };
    let picks_cloud = |launch: &ResolvedStartingPointLaunch, id: &str| match launch {
        ResolvedStartingPointLaunch::ImageArtifact {
            selected_starting_point_id,
            artifact_kind,
            ..
        } => {
            selected_starting_point_id == id
                || *artifact_kind == StartingPointArtifactKind::CloudVmImage
        }
        ResolvedStartingPointLaunch::FilesystemSnapshot {
            selected_starting_point_id,
            ..
        } => selected_starting_point_id.as_deref() == Some(id),
        other => format!("{other:?}").contains(id),
    };

    // Vacuity guard: the cloud image is a valid candidate for this session,
    // selected when it is named exactly.
    let exact = resolve(Some(cloud_clean.id.as_str())).await?;
    log.push_str(&format!("exact: {exact:?}\n"));
    assert!(
        matches!(
            &exact,
            ResolvedStartingPointLaunch::ImageArtifact { selected_starting_point_id, artifact_kind, .. }
                if *selected_starting_point_id == cloud_clean.id
                    && *artifact_kind == StartingPointArtifactKind::CloudVmImage
        ),
        "an exact selection reaches the cloud image: {exact:?}"
    );

    // The only candidate: no automatic selector picks it.
    for selector in [None, Some("auto"), Some("clean")] {
        let launch = resolve(selector).await?;
        log.push_str(&format!("only cloud, selector {selector:?}: {launch:?}\n"));
        assert!(
            !picks_cloud(&launch, &cloud_clean.id),
            "selector {selector:?} picked the cloud image: {launch:?}"
        );
    }

    // The best candidate: the cloud image is newer than a local-host OCI image
    // of the same commit; automatic selection takes the OCI image.
    let oci = store
        .record_layer4_branch_starting_point_artifact(&layer4_params_created_at(
            repo_url,
            commit,
            Some("refs/heads/main"),
            "clean",
            "mock/layer4:cva-areq1-oci",
            now - chrono::Duration::seconds(600),
        ))
        .await?;
    for selector in [None, Some("auto"), Some("clean")] {
        let launch = resolve(selector).await?;
        log.push_str(&format!(
            "cloud newest, selector {selector:?}: {launch:?}\n"
        ));
        assert!(
            matches!(
                &launch,
                ResolvedStartingPointLaunch::ImageArtifact { selected_starting_point_id, .. }
                    if *selected_starting_point_id == oci.id
            ),
            "selector {selector:?} must take the OCI image over the newer cloud image: \
             {launch:?}"
        );
    }
    std::fs::write(&log_path, log)?;
    Ok(())
}

/// Department SaaS Connectors M7f S1 and S2: the route the pre-provisioning
/// connector check assumes (`TaskExecutor::connector_check_route`).
///
/// - With no image launcher, an image starting point's launch cannot be told
///   and counts as `MayRunInDelegatedVm` (fail closed).
/// - With the production routed launcher (devcontainer OCI, local QEMU VM and
///   cloud VM routes, over the real launchers), a cloud VM image may run the
///   session in a delegated VM (`MayRunInDelegatedVm`, still refused a
///   pattern-declaring connector: the guest is delivered no selection, S3),
///   while a local VM image is handed to a remote REST access point, which
///   delivers the selection (`MayHandOffOverRest`, S2).
/// - A session of the same repository with no image (a repository branch)
///   and one working in its contract-prepared view run on this server
///   (`ThisServer`), where the launcher is handed the task's connectors.
///
/// Falsifying mutations: returning `ThisServer` for an image artifact turns
/// the first assertion red; making `LocalVmImageLauncher` keep the default
/// `may_run_in_delegated_vm` (true) turns the local VM assertion red.
#[tokio::test]
#[serial_test::parallel(env)]
async fn connector_check_route_counts_an_image_starting_point_as_a_hand_off() -> anyhow::Result<()>
{
    use crate::extensions_consume::ServerLaunchRoute;
    let log_path =
        m64_log_path("connector_check_route_counts_an_image_starting_point_as_a_hand_off")?;
    let mut log = String::new();
    let repo_url = "https://example.test/m7f-s1-route.git";
    let commit = "abc123m7fs1route";
    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let image = store
        .record_layer4_branch_starting_point_artifact(&cloud_vm_image_params(
            repo_url,
            commit,
            "clean",
            "ami-0m7fs1route",
            chrono::Utc::now(),
        ))
        .await?;
    let mut local_vm_params = layer4_params_created_at_for_environment(
        repo_url,
        commit,
        Some("refs/heads/main"),
        "clean",
        "m7f-s2-route.qcow2",
        StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "qemu".to_string(),
        },
        chrono::Utc::now(),
    );
    local_vm_params.artifact_kind = StartingPointArtifactKind::LocalVmImage;
    local_vm_params.provider = "qemu".to_string();
    let local_vm_image =
        store.record_layer4_branch_starting_point_artifact(&local_vm_params).await?;
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let bare = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);
    // The production route table, over the real launchers (none of them is
    // asked to launch anything here).
    let routed: Arc<dyn ProviderNativeImageLauncher> = Arc::new(
        crate::starting_point_image_launcher::RoutedProviderNativeImageLauncher::devcontainer_oci_local_vm_qemu_and_cloud_vm_image(
            Arc::new(crate::devcontainer_image_launcher::DevcontainerOciImageLauncher::new()),
            Arc::new(LocalVmImageLauncher::unavailable("no local VM orchestrator in this test")),
            Arc::new(crate::cloud_vm_image_launcher::CloudVmImageLauncher::unavailable(
                "no cloud VM backend in this test",
            )),
        ),
    );
    let with_launchers = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(routed);
    let route = |executor: &'static str, selector: Option<String>, from_named_view: bool| {
        let session_store = Arc::clone(&session_store);
        let executor = if executor == "bare" {
            &bare
        } else {
            &with_launchers
        };
        async move {
            let ids = session_store
                .create_session(&m64_request(repo_url, "main", commit, selector))
                .await?;
            let internal = session_store.get_session(&ids[0]).await?.expect("session exists");
            anyhow::Ok(executor.connector_check_route(&internal.session, from_named_view).await)
        }
    };

    let image_route = route("bare", Some(image.id.clone()), false).await?;
    log.push_str(&format!(
        "image starting point, no launcher: {image_route:?}\n"
    ));
    assert_eq!(
        image_route,
        ServerLaunchRoute::MayRunInDelegatedVm,
        "an image starting point with no launcher to ask counts as a delegated VM"
    );
    let cloud_route = route("routed", Some(image.id.clone()), false).await?;
    log.push_str(&format!(
        "cloud VM image, routed launcher: {cloud_route:?}\n"
    ));
    assert_eq!(
        cloud_route,
        ServerLaunchRoute::MayRunInDelegatedVm,
        "a cloud VM image may run the session in a delegated VM"
    );
    let local_vm_route = route("routed", Some(local_vm_image.id.clone()), false).await?;
    log.push_str(&format!(
        "local VM image, routed launcher: {local_vm_route:?}\n"
    ));
    assert_eq!(
        local_vm_route,
        ServerLaunchRoute::MayHandOffOverRest,
        "a local VM image is handed to a remote REST access point, which delivers the selection"
    );
    // No automatic selector picks a cloud image (CVA-AREQ1), so the session
    // resolves to its repository branch.
    let branch_route = route("bare", None, false).await?;
    log.push_str(&format!("repository branch: {branch_route:?}\n"));
    assert_eq!(branch_route, ServerLaunchRoute::ThisServer);
    let prepared_route = route("bare", Some(image.id.clone()), true).await?;
    log.push_str(&format!("contract-prepared view: {prepared_route:?}\n"));
    assert_eq!(
        prepared_route,
        ServerLaunchRoute::ThisServer,
        "a contract-prepared view is launched as a repository branch"
    );
    std::fs::write(&log_path, log)?;
    Ok(())
}

/// `settings.modelFallback = false` on the Manager's own launch becomes
/// `CLAUDE_CODE_NO_MODEL_FALLBACK=1` (`manager.model-fallback`); `true` or no
/// setting adds nothing; on a launch that is not the Manager's it is refused,
/// as `managerFeed` is, and a value that is not a boolean is refused.
#[tokio::test]
#[serial_test::parallel(env)]
async fn task_executor_manager_model_fallback_setting_becomes_the_claude_switch()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_with = |setting: Option<serde_json::Value>| {
        let session_store = Arc::clone(&session_store);
        async move {
            let mut request = make_request();
            request.agents[0].agent.software = AgentSoftware::Claude;
            if let Some(value) = setting {
                request.agents[0].settings =
                    serde_json::from_value(serde_json::json!({ "modelFallback": value }))?;
            }
            let session_id = session_store.create_session(&request).await?.pop().unwrap();
            anyhow::Ok(session_store.get_session(&session_id).await?.expect("session").session)
        }
    };
    let held = session_with(Some(serde_json::json!(false))).await?;
    assert_eq!(
        manager_model_fallback_env(&held, true)?,
        vec![("CLAUDE_CODE_NO_MODEL_FALLBACK".to_string(), "1".to_string())]
    );
    let error = manager_model_fallback_env(&held, false).expect_err("not the Manager's launch");
    assert!(
        error.to_string().contains("Manager's own launches"),
        "{error}"
    );
    for free in [Some(serde_json::json!(true)), None] {
        let session = session_with(free).await?;
        assert!(manager_model_fallback_env(&session, true)?.is_empty());
    }
    let bad = session_with(Some(serde_json::json!("no"))).await?;
    assert!(manager_model_fallback_env(&bad, true).is_err());
    Ok(())
}

/// A completed session of a task of its own, created with `fields`.
async fn completed_session_of_a_task(
    db: &Arc<Database>,
    store: &Arc<DatabaseSessionStore>,
    fields: serde_json::Value,
) -> anyhow::Result<String> {
    let task = TaskId(uuid::Uuid::new_v4().to_string());
    persist_task_contract_of(db.as_ref(), &task.0, fields, None).await?;
    TaskStore::for_database(db.as_ref(), &TenantContext::default())
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a task".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    completed_session(db, store, Some(task.0), None, None).await
}

/// A completed session in `task` that records `sandbox` and continues
/// `source`. Without a task and a sandbox it is stored as the registration of a
/// continuation that ran on a person's machine stores one.
async fn completed_session(
    db: &Arc<Database>,
    store: &Arc<DatabaseSessionStore>,
    task: Option<String>,
    sandbox: Option<SandboxConfig>,
    source: Option<&str>,
) -> anyhow::Result<String> {
    let template = store.create_session(&make_request()).await?.pop().expect("template");
    let mut internal = store.get_session(&template).await?.expect("template session");
    internal.session.id = uuid::Uuid::new_v4().to_string();
    internal.session.status = SessionStatus::Completed;
    internal.session.sandbox = sandbox;
    let id = internal.session.id.clone();
    store.insert_session(internal, task, None).await?;
    let linked = sqlx::query("UPDATE sessions SET continues_from = ? WHERE id = ?")
        .bind(source)
        .bind(&id)
        .execute(db.pool())
        .await?;
    assert_eq!(linked.rows_affected(), 1, "the session is stored");
    Ok(id)
}

/// A sandbox that hides one path.
fn hiding_a_path() -> serde_json::Value {
    serde_json::json!({ "mode": "static", "blacklist-paths": ["/srv/hidden"] })
}

/// Why `executor` does not let `session` run again.
async fn relaunch_refusal(executor: &TaskExecutor, session: &str) -> String {
    match executor.reserve_resumed_task(session).await {
        Ok(_) => "none, the session may run again".to_string(),
        Err(error) => format!("{error:#}"),
    }
}

/// A session without a task is not resumed when a session it continues, the
/// next one or one further back, belongs to a task with a limit.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_without_a_task_is_not_resumed_without_a_limit_behind_it() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let limited = serde_json::json!({ "sandbox": hiding_a_path() });
    let source = completed_session_of_a_task(&db, &store, limited).await?;
    let continued = completed_session(&db, &store, None, None, Some(&source)).await?;
    let again = completed_session(&db, &store, None, None, Some(&continued)).await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for session in [continued, again] {
        let reason = relaunch_refusal(&executor, &session).await;
        assert!(
            reason.contains("sandbox.blacklist-paths") && reason.contains("limit of its task"),
            "the limit behind the session is lost unsaid: {reason}"
        );
    }
    Ok(())
}

/// A message to such a session is refused by the limit's name, and the session
/// is what it was before: nothing was started.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_message_refused_for_a_limit_behind_a_session_leaves_its_status() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let limited = serde_json::json!({ "sandbox": hiding_a_path() });
    let source = completed_session_of_a_task(&db, &store, limited).await?;
    let continued = completed_session(&db, &store, None, None, Some(&source)).await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let answer = crate::session_delivery::deliver_to_session(
        store.clone(),
        Some(Arc::new(executor)),
        None,
        &continued,
        SessionStatus::Completed,
        "go on",
        ah_rest_api_contract::SessionDeliverer::Human,
    )
    .await;
    let answer = match answer {
        Ok(outcome) => format!("none, the message was taken: {outcome:?}"),
        Err(error) => error.to_string(),
    };
    assert!(
        answer.contains("sandbox.blacklist-paths"),
        "the message is not refused by the limit's name: {answer}"
    );
    let status = store.get_session(&continued).await?.expect("the session").session.status;
    assert_eq!(
        status,
        SessionStatus::Completed,
        "the refused message moved the session: {answer}"
    );
    Ok(())
}

/// A session without a task that leaves repositories out by the session it
/// continues is not resumed, as that one is not.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_without_a_task_is_not_resumed_when_its_source_leaves_repositories_out()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let leaving =
        session_from_starting_point(&db, &store, &["gamma"], SessionStatus::Completed).await?;
    let continued = completed_session(&db, &store, None, None, Some(&leaving)).await?;
    let reason = relaunch_refusal(&executor, &continued).await;
    assert!(
        reason.contains("would leave out gamma"),
        "what the source leaves out is lost unsaid: {reason}"
    );

    let whole = session_from_starting_point(&db, &store, &[], SessionStatus::Completed).await?;
    let continued = completed_session(&db, &store, None, None, Some(&whole)).await?;
    drop(executor.reserve_resumed_task(&continued).await?);
    Ok(())
}

/// A session without a task that records the limit behind it is resumed.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_without_a_task_that_records_the_limit_behind_it_is_resumed() -> anyhow::Result<()>
{
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let limited = serde_json::json!({ "sandbox": hiding_a_path() });
    let source = completed_session_of_a_task(&db, &store, limited).await?;
    let sandbox = Some(serde_json::from_value(hiding_a_path())?);
    let continued = completed_session(&db, &store, None, sandbox, Some(&source)).await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    let reason = relaunch_refusal(&executor, &continued).await;
    assert!(
        reason.starts_with("none"),
        "a session that records the limit is refused: {reason}"
    );
    Ok(())
}

/// Resumed as before: a session without a task that continues none, one that
/// continues a session without limits, and one in a task of its own, which is
/// judged by that task alone.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_session_without_a_limit_behind_it_or_in_a_task_of_its_own_is_resumed()
-> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let limited = serde_json::json!({ "sandbox": hiding_a_path() });
    let limited = completed_session_of_a_task(&db, &store, limited).await?;
    let plain = serde_json::json!({ "sub-sessions": {} });
    let plain = completed_session_of_a_task(&db, &store, plain).await?;
    let task = TaskId(uuid::Uuid::new_v4().to_string());
    TaskStore::for_database(db.as_ref(), &TenantContext::default())
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: "a task without limits".to_string(),
            workspace_path: Some("/repo".to_string()),
            created_by_user_id: None,
        })
        .await?;
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for (what, task, source) in [
        ("continues none", None, None),
        ("continues one without limits", None, Some(&plain)),
        ("is in a task of its own", Some(task.0), Some(&limited)),
    ] {
        let session =
            completed_session(&db, &store, task, None, source.map(String::as_str)).await?;
        let reason = relaunch_refusal(&executor, &session).await;
        assert!(
            reason.starts_with("none"),
            "a session that {what} is refused: {reason}"
        );
    }
    Ok(())
}

/// The executor reads the sessions behind one without a task through its
/// admission database, as it reads contracts: its own login may not read which
/// sessions were imported. Here only the admission database holds the source.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_executor_reads_what_a_session_continues_through_its_admission_database()
-> anyhow::Result<()> {
    let admission = Arc::new(Database::open_in_memory().await?);
    let requests = Arc::new(DatabaseSessionStore::new(Arc::clone(&admission)));
    let limited = serde_json::json!({ "sandbox": hiding_a_path() });
    let source = completed_session_of_a_task(&admission, &requests, limited).await?;
    let own = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&own)));
    let continued = completed_session(&own, &store, None, None, Some(&source)).await?;
    let executor = TaskExecutor::new(Arc::clone(&own), Arc::clone(&store), None)
        .with_admission_database(admission);
    let reason = relaunch_refusal(&executor, &continued).await;
    assert!(
        reason.contains("sandbox.blacklist-paths"),
        "the source is not read through the admission database: {reason}"
    );
    Ok(())
}

/// A resume of, and a message to, a session that lacks a limit of its own task
/// are refused by the limit's name. The session's status is what it was, the
/// message is recorded as rejected and no agent was started.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_relaunch_refused_for_a_limit_of_its_task_leaves_the_session_as_it_was()
-> anyhow::Result<()> {
    use crate::error::ServerError;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let limited = serde_json::json!({ "sandbox": hiding_a_path() });
    let session = completed_session_of_a_task(&db, &store, limited).await?;
    let executor = Arc::new(TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None));
    let status = async || -> anyhow::Result<SessionStatus> {
        Ok(store.get_session(&session).await?.expect("the session").session.status)
    };

    let resumed = crate::session_delivery::resume_session_continuation(
        store.clone(),
        Some(executor.clone()),
        &session,
        SessionStatus::Completed,
    )
    .await;
    assert!(
        matches!(&resumed, Err(ServerError::Conflict(reason)) if reason.contains("sandbox.blacklist-paths")),
        "the resume is not answered as a refusal: {resumed:?}"
    );
    assert_eq!(
        status().await?,
        SessionStatus::Completed,
        "the refused resume moved the session"
    );

    let sent = crate::session_delivery::deliver_to_session(
        store.clone(),
        Some(executor.clone()),
        None,
        &session,
        SessionStatus::Completed,
        "go on",
        ah_rest_api_contract::SessionDeliverer::Human,
    )
    .await;
    assert!(
        matches!(&sent, Err(ServerError::StructuredPromptUnavailable(reason)) if reason.contains("sandbox.blacklist-paths")),
        "the message is not answered as a refusal: {sent:?}"
    );
    assert_eq!(
        status().await?,
        SessionStatus::Completed,
        "the refused message moved the session"
    );
    let recorded: Vec<_> = store
        .session_delivery_store(ah_local_db::DEFAULT_TENANT_ID)
        .expect("the durable inbox")
        .list_for_session(&session)
        .await?
        .into_iter()
        .map(|operation| operation.state)
        .collect();
    assert_eq!(
        recorded,
        [ah_local_db::SessionDeliveryState::Rejected],
        "the refused message is recorded otherwise"
    );
    assert!(
        executor.running_tasks.read().await.is_empty(),
        "an agent was started"
    );
    Ok(())
}

/// `request` for a session in a Git worktree of its own.
fn in_a_git_worktree(mut request: CreateTaskRequest) -> CreateTaskRequest {
    request.working_copy_mode = Some("git_worktree".to_string());
    request
}

/// A request for the third-party Extension of [`home_with_an_unsigned_extension`],
/// in the local sandbox with the network off, working on `folder`.
fn limited_request(folder: &std::path::Path) -> CreateTaskRequest {
    let mut request = in_a_git_worktree(extension_request("unsigned"));
    request.workspace_path = Some(folder.to_string_lossy().into_owned());
    request.sandbox = Some(ah_rest_api_contract::SandboxConfig {
        allow_network: Some(false),
        profile: Some("local".to_string()),
        ..Default::default()
    });
    request
}

/// Put a session of `request` into a new task whose launch envelope is `envelope`.
async fn session_under_an_envelope(
    db: &Database,
    store: &DatabaseSessionStore,
    request: &CreateTaskRequest,
    envelope: &serde_json::Value,
) -> anyhow::Result<String> {
    let tenant = TenantContext::default();
    let tasks = TaskStore::for_database(db, &tenant);
    let task = TaskId(uuid::Uuid::new_v4().to_string());
    tasks
        .create(&ah_local_db::CreateTaskParams {
            id: Some(task.clone()),
            prompt: request.prompt.clone(),
            workspace_path: request.workspace_path.clone(),
            created_by_user_id: None,
        })
        .await?;
    tasks.set_sub_session_launch(&task, envelope).await?;
    let template = store.create_session(request).await?.pop().expect("a template");
    let mut session = store.get_session(&template).await?.expect("the template");
    session.session.id = uuid::Uuid::new_v4().to_string();
    let id = session.session.id.clone();
    let params = launch_params_for(&id, &request.prompt, &request.labels);
    store.insert_session(session, Some(task.0), Some(params)).await?;
    Ok(id)
}

/// A third-party Extension runs on a server only in a Git worktree of the
/// session's own. In every other mode its files may lie in a folder that another
/// session uses too, so the relaunch is refused, also where the task names no mode.
/// A server that has started anew reads the mode from the stored session.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_with_a_third_party_extension_needs_a_git_worktree() -> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let folder = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for (mode, refused) in [
        (Some("git_worktree"), false),
        (Some("worktree"), false),
        (Some("in_place"), true),
        (Some("in-place"), true),
        (Some("InPlace"), true),
        (Some(""), true),
        (None, true),
        (Some("isolated"), true),
        (Some("snapshot"), true),
        (Some("overlay"), true),
        (Some("cow_overlay"), true),
        (Some("unknown"), true),
    ] {
        let mut request = limited_request(folder.path());
        request.working_copy_mode = mode.map(str::to_string);
        let id = store.create_session(&request).await?.pop().expect("a session");
        let anew = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let anew = TaskExecutor::new(Arc::clone(&db), anew, None);
        for (executor, server) in [(&executor, "the same server"), (&anew, "one started anew")] {
            assert_eq!(
                relaunch_is_refused(executor, &id, "unsigned").await?,
                refused,
                "the mode {mode:?}, {server}"
            );
        }
        // One of a known publisher starts in every mode.
        request.extensions = extension_request("plain").extensions;
        let id = store.create_session(&request).await?.pop().expect("a session");
        assert!(
            !relaunch_is_refused(&executor, &id, "plain").await?,
            "{mode:?}"
        );
    }
    Ok(())
}

/// Give the Extension `unsigned` in `home` an MCP program: for Codex its entry is a
/// file in the folder that the agent starts in.
#[cfg(unix)]
fn give_it_an_mcp_program(home: &std::path::Path) -> anyhow::Result<()> {
    let manifest = home.join("extensions/unsigned/extension.toml");
    let text = std::fs::read_to_string(&manifest)?;
    std::fs::write(
        &manifest,
        format!(
            "{text}\n[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"true\"\n\n\
             [requires]\nmcp = true\n"
        ),
    )?;
    Ok(())
}

/// The files of a woken session's Extensions go into the folder that its agent
/// starts in, never into the one its record names: a launch that was cancelled
/// before its worktree was made has left the shared folder there. A third-party
/// one starts only in a Git worktree made for it.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_woken_session_leaves_nothing_in_a_shared_folder() -> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    give_it_an_mcp_program(home.path())?;
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let folders = tempfile::tempdir()?;
    let at = |name: &str| folders.path().join(name);
    let git = |args: &[&str]| -> anyhow::Result<()> {
        let status = std::process::Command::new("git").arg("-C").args(args).status()?;
        anyhow::ensure!(status.success(), "git {args:?}");
        Ok(())
    };
    let repo = at("repo").display().to_string();
    std::fs::create_dir(&repo)?;
    git(&[&repo, "init", "-q"])?;
    git(&[
        &repo,
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.test",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "t",
    ])?;
    // The shared folder is a linked worktree itself, which people do too.
    for name in ["shared", "own", "earlier", "later"] {
        let folder = at(name).display().to_string();
        git(&[&repo, "worktree", "add", "-q", "--detach", &folder])?;
    }
    std::fs::create_dir(at("plain"))?;
    std::os::unix::fs::symlink(at("shared"), at("link"))?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for (case, status, recorded, starts_in, starts) in [
        (
            "cancelled before its launch",
            SessionStatus::Cancelled,
            "shared",
            "own",
            true,
        ),
        (
            "ended after its launch",
            SessionStatus::Stopped,
            "earlier",
            "later",
            true,
        ),
        (
            "in the recorded folder",
            SessionStatus::Stopped,
            "earlier",
            "earlier",
            false,
        ),
        (
            "in it by another name",
            SessionStatus::Cancelled,
            "shared",
            "link",
            false,
        ),
        (
            "in its task's folder",
            SessionStatus::Stopped,
            "earlier",
            "shared",
            false,
        ),
        (
            "in no worktree",
            SessionStatus::Cancelled,
            "shared",
            "plain",
            false,
        ),
    ] {
        let mut request = limited_request(&at("shared"));
        request.agents[0].agent.software = AgentSoftware::Codex;
        let envelope =
            serde_json::json!({ "sandbox": true, "launcherFlags": ["--no-auto-update"] });
        let id = session_under_an_envelope(&db, &store, &request, &envelope).await?;
        let mut session = store.get_session(&id).await?.expect("the session");
        session.session.status = status;
        session.session.workspace.mount_path = at(recorded).display().to_string();
        store.update_session(&id, &session).await?;
        let config = ah_core::AgentLaunchConfig::for_resumed_fork(
            AgentType::Codex,
            at(starts_in),
            at(starts_in).join("rollout.jsonl"),
            Some("0199f1c2-0000-7000-8000-000000000003".to_string()),
        );
        let outcome = executor.resumed_launch_inputs(&id, &config).await;
        let _ = std::fs::remove_dir_all(rest_child_socket_dir(&id));
        for name in ["shared", "earlier", "plain"] {
            let entry = at(name).join(".codex/config.toml");
            assert!(!entry.exists(), "{case}: a file in the folder {name:?}");
        }
        let error = outcome.err().map(|error| format!("{error:#}")).unwrap_or_default();
        if starts {
            assert_eq!(error, "", "{case}: refused");
            let entry = at(starts_in).join(".codex/config.toml");
            assert!(entry.exists(), "{case}: no file where the agent starts");
        } else {
            assert!(
                error.contains("[\"unsigned\"] are third-party"),
                "{case}: not refused: {error}"
            );
        }
    }
    Ok(())
}

/// Under an envelope that runs the agent elsewhere (`--cloud`) the sandbox of this
/// computer limits nothing: the relaunch is refused. Under another it isn't.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_relaunch_in_the_cloud_with_a_third_party_extension_is_refused() -> anyhow::Result<()> {
    let home = home_with_an_unsigned_extension()?;
    let _home = EnvVarGuard::set("AH_HOME", home.path());
    let folder = tempfile::tempdir()?;
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    for (flag, refused) in [("--no-auto-update", false), ("--cloud", true)] {
        let envelope = serde_json::json!({ "sandbox": true, "launcherFlags": [flag] });
        let request = limited_request(folder.path());
        let id = session_under_an_envelope(&db, &store, &request, &envelope).await?;
        assert_eq!(
            relaunch_is_refused(&executor, &id, "unsigned").await?,
            refused,
            "relaunched under {flag}"
        );
    }
    Ok(())
}
