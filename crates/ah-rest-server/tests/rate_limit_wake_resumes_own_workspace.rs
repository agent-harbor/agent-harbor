// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session parked until its rate-limit reset is woken through the daemon's
//! real wake path and resumes in a workspace branched from its OWN workspace,
//! on the Git and the Btrfs snapshot providers.
//!
//! The path driven is the production one end to end, from the park to the
//! relaunch: `ah_local_db::park_session_for_rate_limit` (what the LLM API
//! proxy calls when it parks a session) moves a running session `Dormant`;
//! [`RateLimitWakeWorker::tick`] at the reset delivers the system
//! continuation through `deliver_to_session`, which resumes the `Dormant`
//! session with `RestSessionResumer` and the production
//! `ProductionResumeMachinery::for_controller` (the production snapshot
//! provider factories, the real forker and session writers). The resumed
//! launch reaches the controller's `launch_resumed_task`.
//!
//! Before this test's fix the resume branched from a snapshot reference with
//! no metadata, resolved against whatever provider the workspace's path
//! detected: the Btrfs provider panicked on it (ending the REST server) and
//! the Git provider refused it, so no parked session on either could be woken.
//!
//! MOCKS, JUSTIFIED. One substitution: the [`TaskController`], at the
//! process-spawn boundary. It records the resumed launch's configuration
//! instead of starting an agent CLI (which would call a model), and answers
//! the park's retirement of a live process, which this test has none of. The
//! database (SQLite), the session store, the park, the wake worker, the
//! delivery and resume path, the snapshot providers, git, the Btrfs file
//! system and its privileged snapshot daemon are real.
//!
//! The Btrfs case needs the shared Btrfs test file system and its snapshot
//! daemon (`just create-test-filesystems`), as every Btrfs test in this
//! workspace does; without them it says so and returns, by that convention.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/Session-Lifecycle.md

#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use ah_domain_types::{
    AccountLineageReason, AgentChoice, AgentSoftware, AgentSoftwareBuild, RateLimitWaitMode,
    SessionAccountAffinity, SessionAccountEvent,
};
use ah_fs_snapshots::WorkingCopyMode;
use ah_local_db::{Database, SessionEventStore, TenantContext};
use ah_rest_api_contract::{
    CreateTaskRequest, DURABLE_ACCOUNT_EVENT_CODEC, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionStatus,
};
use ah_rest_server::dependencies::{AgentProcessOwnership, ResumeMaterialization, TaskController};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::rate_limit_wake::RateLimitWakeWorker;
use async_trait::async_trait;

const ACCOUNT: &str = "company-a-primary";
const RESET_AT_MS: u64 = 1_760_000_600_000;

/// The process-spawn boundary (see the header).
#[derive(Default)]
struct LaunchRecordingController {
    parked: Mutex<Vec<String>>,
    launched: Mutex<Vec<(String, PathBuf)>>,
}

#[async_trait]
impl TaskController for LaunchRecordingController {
    fn resume_materialization(&self) -> ResumeMaterialization {
        ResumeMaterialization::LocalFilesystemFork
    }

    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn park_task(&self, session_id: &str) -> anyhow::Result<bool> {
        self.parked.lock().unwrap().push(session_id.to_string());
        Ok(false)
    }

    async fn agent_process_ownership(&self, _session_id: &str) -> AgentProcessOwnership {
        AgentProcessOwnership::NotRunning
    }

    async fn launch_resumed_task(
        &self,
        session_id: &str,
        launch_config: &ah_core::AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        self.launched
            .lock()
            .unwrap()
            .push((session_id.to_string(), launch_config.workspace_path.clone()));
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        _session_id: &str,
        _message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        Ok(())
    }
}

fn request(working_copy: &str, workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        priority: None,
        origin_front_end: None,
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "rate-limit park".to_string(),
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
        workspace_path: Some(workspace.display().to_string()),
        working_copy_mode: Some(working_copy.to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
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
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A running session whose workspace is `workspace`, made in `working_copy`
/// mode, parked by the proxy's park until [`RESET_AT_MS`].
async fn parked_session(
    working_copy: &str,
    workspace: &Path,
) -> (Arc<Database>, Arc<dyn SessionStore>, String) {
    let database = Arc::new(Database::open_in_memory().await.unwrap());
    let rest_store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(database.clone()));
    let session_id = rest_store
        .create_session(&request(working_copy, workspace))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let mut session = rest_store.get_session(&session_id).await.unwrap().unwrap();
    session.session.status = SessionStatus::Running;
    // As the executor records a provisioned workspace (`provision_workspace`).
    session.session.workspace.snapshot_provider = working_copy.to_string();
    session.session.workspace.mount_path = workspace.display().to_string();
    rest_store.update_session(&session_id, &session).await.unwrap();

    let tenant = TenantContext::default();
    let store = ah_local_db::SessionStore::for_database(&database, &tenant);
    let mut affinity = SessionAccountAffinity::default();
    affinity.bind(
        ACCOUNT,
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        1,
    );
    store.record_account_affinity(&session_id, &affinity).await.unwrap();
    let events = SessionEventStore::for_database(&database, tenant.org_id().as_str());
    assert!(
        ah_local_db::park_session_for_rate_limit(
            &store,
            &events,
            DURABLE_ACCOUNT_EVENT_CODEC,
            &session_id,
            &SessionAccountEvent::SessionWaitingForRateLimitReset {
                account: ACCOUNT.to_string(),
                provider: Some("anthropic".to_string()),
                limit_window: Some("5h".to_string()),
                reset_at_ms: RESET_AT_MS,
                wait_seconds: 600,
                mode: RateLimitWaitMode::ParkDormant,
            },
            RESET_AT_MS - 600_000,
        )
        .await
        .unwrap(),
        "the park moved the live session Dormant"
    );
    (database, rest_store, session_id)
}

/// Park, then wake at the reset through the real worker; the workspace the
/// resumed launch runs in, or the reason the wake-up failed.
async fn park_and_wake(
    working_copy: &str,
    workspace: &Path,
) -> (Result<PathBuf, String>, SessionStatus) {
    let (database, store, session_id) = parked_session(working_copy, workspace).await;
    let parked = store.get_session(&session_id).await.unwrap().unwrap().session.status;
    assert!(
        matches!(parked, SessionStatus::Paused),
        "the park left the session Dormant: {parked:?}"
    );
    let controller = Arc::new(LaunchRecordingController::default());
    let worker = RateLimitWakeWorker::new(
        database,
        store.clone(),
        Some(controller.clone() as Arc<dyn TaskController>),
    );
    let report = worker.tick(RESET_AT_MS + 1).await;
    let status = store.get_session(&session_id).await.unwrap().unwrap().session.status;
    let launched = controller.launched.lock().unwrap().clone();
    if report.woken.iter().any(|(id, _)| id == &session_id) {
        assert_eq!(launched.len(), 1, "one resumed launch: {launched:?}");
        (Ok(launched[0].1.clone()), status)
    } else {
        (
            Err(format!("not woken: {report:?}; launched {launched:?}")),
            status,
        )
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

/// The session's worktree, made as `ah branch create --working-copy worktree
/// --fs-snapshots git` makes it, with the agent's uncommitted edit in it.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_parked_session_on_a_git_worktree_resumes_from_its_own_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    // The Git provider keeps worktrees and shadow repositories under the
    // cache directory: a private one.
    // SAFETY: serialised with every other env-mutating test (`serial(env)`).
    unsafe { std::env::set_var("XDG_CACHE_HOME", tmp.path().join("cache")) };
    let source = tmp.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("a.txt"), "original\n").unwrap();
    git(&source, &["init", "-q"]);
    git(&source, &["add", "."]);
    git(&source, &["commit", "-qm", "source"]);
    let worktree =
        ah_fs_snapshots::provider_for_kind(&source, ah_fs_snapshots::SnapshotProviderKind::Git)
            .expect("the Git provider")
            .prepare_writable_workspace(&source, WorkingCopyMode::Worktree)
            .expect("the session's worktree")
            .exec_path;
    std::fs::write(worktree.join("a.txt"), "the agent's edit\n").unwrap();

    let (resumed, status) = park_and_wake("git_worktree", &worktree).await;
    let resumed = resumed.unwrap_or_else(|e| panic!("the parked session was not resumed: {e}"));
    assert_ne!(
        resumed, worktree,
        "the resume runs in a branch, not over the dormant workspace"
    );
    assert_ne!(
        resumed, source,
        "the resume does not run in the source checkout"
    );
    assert_eq!(
        std::fs::read_to_string(resumed.join("a.txt")).unwrap(),
        "the agent's edit\n",
        "the resumed workspace is branched from the session's own worktree"
    );
    assert_eq!(
        std::fs::read_to_string(source.join("a.txt")).unwrap(),
        "original\n",
        "the source checkout is untouched"
    );
    assert!(
        matches!(status, SessionStatus::Running),
        "the woken session is live: {status:?}"
    );
    unsafe { std::env::remove_var("XDG_CACHE_HOME") };
}

/// A workspace that is gone by the reset: the wake-up fails with that reason,
/// the session stays parked and due, and nothing panics.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_parked_session_whose_workspace_is_gone_is_refused_with_the_reason() {
    let tmp = tempfile::tempdir().unwrap();
    // SAFETY: serialised with every other env-mutating test (`serial(env)`).
    unsafe { std::env::set_var("XDG_CACHE_HOME", tmp.path().join("cache")) };
    let gone = tmp.path().join("gone");
    let (resumed, status) = park_and_wake("git_worktree", &gone).await;
    let reason = resumed.expect_err("a session with no workspace cannot be resumed");
    assert!(reason.contains("not woken"), "{reason}");
    assert!(
        !matches!(status, SessionStatus::Running),
        "the refused session is not reported live: {status:?}"
    );
    unsafe { std::env::remove_var("XDG_CACHE_HOME") };
}

/// The shared Btrfs test subvolume, when the test file system and its
/// snapshot daemon are set up (`just create-test-filesystems`).
fn btrfs_test_subvolume() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let subvol = PathBuf::from(home).join(".cache/agent-harbor/btrfs_mount/test_subvol");
    let mounted = Command::new("mountpoint")
        .arg("-q")
        .arg(subvol.parent()?)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    (mounted && subvol.is_dir()).then_some(subvol)
}

/// A session whose workspace is a Btrfs subvolume (a `snapshot` working
/// copy, detected as Btrfs) resumes from a snapshot of that subvolume, made
/// by the privileged snapshot daemon.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_parked_session_on_a_btrfs_subvolume_resumes_from_its_own_subvolume() {
    let Some(base) = btrfs_test_subvolume() else {
        println!(
            "Skipping Btrfs test: test filesystem not available (run 'just create-test-filesystems')"
        );
        return;
    };
    let entries = |dir: &Path| -> std::collections::BTreeSet<PathBuf> {
        std::fs::read_dir(dir)
            .map(|it| it.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    let before = entries(&base);
    let workspace = base.join(format!("resume-own-{}", std::process::id()));
    let created = Command::new("btrfs")
        .args(["subvolume", "create"])
        .arg(&workspace)
        .status()
        .expect("run btrfs");
    assert!(
        created.success(),
        "btrfs subvolume create {}",
        workspace.display()
    );
    std::fs::write(workspace.join("a.txt"), "the agent's edit\n").unwrap();

    let (resumed, status) = park_and_wake("snapshot", &workspace).await;
    let outcome = resumed.map(|path| {
        (
            path.clone(),
            std::fs::read_to_string(path.join("a.txt")).unwrap_or_default(),
        )
    });
    // Remove what the test made before asserting: the workspace, and the
    // snapshot and branch the resume made beside it (subvolumes too).
    for made in entries(&base).difference(&before) {
        let _ = Command::new("btrfs").args(["subvolume", "delete"]).arg(made).status();
    }
    let (resumed, contents) =
        outcome.unwrap_or_else(|e| panic!("the parked session was not resumed: {e}"));
    assert_ne!(
        resumed, workspace,
        "the resume runs in a clone, not over the dormant workspace"
    );
    assert_eq!(
        contents, "the agent's edit\n",
        "the clone is of the session's own subvolume"
    );
    assert!(
        matches!(status, SessionStatus::Running),
        "the woken session is live: {status:?}"
    );
}
