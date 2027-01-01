// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateSnapshotRequest, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionBranchRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m10-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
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
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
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
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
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

async fn create_m10_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M10 tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

#[tokio::test]
async fn test_session_branch_from_midpoint_uses_expected_snapshot() -> anyhow::Result<()> {
    let mut log = TestLog::new("midpoint-snapshot");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;

    let server = create_m10_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M10 midpoint branch",
        ))
        .await?;
    let parent_session_id = task.session_ids.first().expect("session id").clone();

    fs::write(workspace.join("story.txt"), "base\niteration-one\n")?;
    let _first = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("moment-iteration-one".to_string()),
        })
        .await?;

    fs::write(
        workspace.join("story.txt"),
        "base\niteration-one\niteration-two\n",
    )?;
    fs::write(workspace.join("midpoint-only.txt"), "visible at midpoint\n")?;
    let midpoint = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("moment-iteration-two".to_string()),
        })
        .await?;

    fs::write(
        workspace.join("story.txt"),
        "base\niteration-one\niteration-two\nparent-late\n",
    )?;
    fs::write(
        workspace.join("parent-late.txt"),
        "must not appear in child\n",
    )?;
    let parent_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("parent-head-after-fork-point".to_string()),
        })
        .await?;

    let branch = client
        .branch_session(
            &parent_session_id,
            &SessionBranchRequest {
                snapshot_id: None,
                moment_id: Some("moment-iteration-two".to_string()),
                name: Some("midpoint-child".to_string()),
                injected_message: Some("continue from iteration two".to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await?;
    log.record(format!(
        "parent {} midpoint {} parent-head {} child {} branch {}",
        parent_session_id, midpoint.id, parent_head.id, branch.id, branch.branch_id
    ));

    assert_eq!(branch.parent_session_id, parent_session_id);
    assert_eq!(branch.parent_session_ids, vec![parent_session_id.clone()]);
    assert_eq!(branch.moment_id.as_deref(), Some("moment-iteration-two"));
    assert_eq!(branch.snapshot_id, midpoint.id);
    assert_eq!(branch.base_snapshot.id, midpoint.id);
    assert_eq!(branch.head_snapshot.id, midpoint.id);

    let child_workspace = PathBuf::from(&branch.workspace_mount);
    assert_eq!(
        fs::read_to_string(child_workspace.join("story.txt"))?,
        "base\niteration-one\niteration-two\n"
    );
    assert_eq!(
        fs::read_to_string(child_workspace.join("midpoint-only.txt"))?,
        "visible at midpoint\n"
    );
    assert!(
        !child_workspace.join("parent-late.txt").exists(),
        "child workspace must not include parent changes after the fork point"
    );

    let child = client.get_session(&branch.id).await?;
    assert_eq!(child.parent_session_ids, vec![parent_session_id.clone()]);
    assert_eq!(child.forked_from.as_ref().unwrap().snapshot.id, midpoint.id);
    assert_eq!(
        child.agentharborfs_branch_id.as_deref(),
        Some(branch.branch_id.as_str())
    );
    assert_eq!(child.workspace.mount_path, branch.workspace_mount);

    server.stop().await;

    let restarted = create_m10_server(temp.path()).await?;
    let restarted_client = RestClient::from_url(&restarted.base_url, AuthConfig::default())?;
    let restarted_child = restarted_client.get_session(&branch.id).await?;
    assert_eq!(
        restarted_child.parent_session_ids,
        vec![parent_session_id.clone()],
        "session DAG parent edge should survive a server restart"
    );
    assert_eq!(
        restarted_child.forked_from.as_ref().map(|fork| fork.parent_session_id.as_str()),
        Some(parent_session_id.as_str())
    );
    assert_eq!(
        restarted_child.forked_from.as_ref().map(|fork| fork.snapshot.id.as_str()),
        Some(midpoint.id.as_str())
    );

    let task_sessions = restarted_client.get_task_sessions(&task.task_id).await?;
    let child_summary = task_sessions
        .sessions
        .iter()
        .find(|session| session.id == branch.id)
        .expect("child session summary");
    assert_eq!(child_summary.parent_session_ids, vec![parent_session_id]);
    assert_eq!(
        child_summary.forked_from.as_ref().map(|fork| fork.snapshot.id.as_str()),
        Some(midpoint.id.as_str())
    );

    restarted.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m10_session_forking() -> anyhow::Result<()> {
    let mut log = TestLog::new("e2e-session-forking");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("task.txt"), "start\n")?;

    let server = create_m10_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(&workspace, "complete REST M10 e2e"))
        .await?;
    let parent_session_id = task.session_ids.first().expect("session id").clone();

    fs::write(workspace.join("task.txt"), "start\niteration-one\n")?;
    client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("scripted-moment-one".to_string()),
        })
        .await?;

    fs::write(
        workspace.join("task.txt"),
        "start\niteration-one\niteration-two\n",
    )?;
    let fork_snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("scripted-moment-two".to_string()),
        })
        .await?;

    let child = client
        .branch_session(
            &parent_session_id,
            &SessionBranchRequest {
                snapshot_id: Some(fork_snapshot.id.clone()),
                moment_id: Some("scripted-moment-two".to_string()),
                name: Some("scripted-child".to_string()),
                injected_message: Some("try alternate ending".to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await?;

    fs::write(
        workspace.join("task.txt"),
        "start\niteration-one\niteration-two\nparent-path\n",
    )?;
    fs::write(workspace.join("parent-only.txt"), "parent diverged\n")?;
    let parent_after = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("scripted-parent-after-branch".to_string()),
        })
        .await?;

    let child_workspace = PathBuf::from(&child.workspace_mount);
    fs::write(
        child_workspace.join("task.txt"),
        "start\niteration-one\niteration-two\nchild-path\n",
    )?;
    fs::write(child_workspace.join("child-only.txt"), "child diverged\n")?;
    let child_after = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(child.id.clone()),
            branch_id: Some(child.branch_id.clone()),
            name: Some("scripted-child-after-branch".to_string()),
        })
        .await?;

    let child_diff = client.diff_session(&child.id).await?;
    log.record(format!(
        "parent {} fork {} parent-after {} child {} child-after {}",
        parent_session_id, fork_snapshot.id, parent_after.id, child.id, child_after.id
    ));
    assert!(child_diff.diff.contains("+child-path"));
    assert!(child_diff.diff.contains("+child diverged"));
    assert!(!child_diff.diff.contains("parent-path"));
    assert!(!child_diff.diff.contains("parent diverged"));

    let child_branch_file =
        client.read_agentharborfs_branch_file(&child.branch_id, "task.txt").await?;
    assert_eq!(
        String::from_utf8(child_branch_file.bytes)?,
        "start\niteration-one\niteration-two\nchild-path\n"
    );

    let task_sessions = client.get_task_sessions(&task.task_id).await?;
    let parent_summary = task_sessions
        .sessions
        .iter()
        .find(|session| session.id == parent_session_id)
        .expect("parent session summary");
    let child_summary = task_sessions
        .sessions
        .iter()
        .find(|session| session.id == child.id)
        .expect("child session summary");
    assert!(parent_summary.parent_session_ids.is_empty());
    assert_eq!(
        child_summary.parent_session_ids,
        vec![parent_session_id.clone()]
    );
    assert_eq!(
        child_summary.forked_from.as_ref().map(|fork| fork.snapshot.id.as_str()),
        Some(fork_snapshot.id.as_str())
    );
    assert_eq!(
        child_summary.agentharborfs_branch_id.as_deref(),
        Some(child.branch_id.as_str())
    );

    assert!(
        !child_workspace.join("parent-only.txt").exists(),
        "child workspace must remain independent from later parent writes"
    );
    assert!(
        !workspace.join("child-only.txt").exists(),
        "parent workspace must remain independent from child writes"
    );

    server.stop().await;
    Ok(())
}

/// specs/Session-Analytics.md: "Launch VCS metadata must remove URL credentials
/// before storage." The task's own records — its launch parameters and the
/// task row, whose workspace path falls back to the repository URL — are
/// stored too, and nothing that reads them needs the credential: the executor
/// uses the URL only as repository identity (starting-point lookup). The
/// whole database is scanned so a column added later cannot reintroduce it.
#[tokio::test]
async fn task_launch_stores_no_repository_credentials() -> anyhow::Result<()> {
    let mut log = TestLog::new("task-redacted-repo-url");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;

    let server = create_m10_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let mut request = sample_task_request(&workspace, "task with credentialed remote");
    request.repo.url =
        Some("https://user:secret-token@example.invalid/project.git?access_token=secret".parse()?);
    let task = client.create_task(&request).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    let mut without_workspace = request.clone();
    without_workspace.workspace_path = None;
    let fallback = client.create_task(&without_workspace).await;
    log.record(format!(
        "task without workspace path: {:?}",
        fallback.as_ref().map(|t| &t.session_ids)
    ));
    server.stop().await;

    let db = ah_local_db::Database::open_sqlite_path(
        &temp.path().join("rest.sqlite"),
        &ah_local_db::PoolConfig::default(),
    )
    .await?;
    let tenant = ah_local_db::TenantContext::default();
    let record = ah_local_db::TaskLaunchParamsStore::new(db.pool(), &tenant)
        .get_by_session(&session_id)
        .await?
        .expect("launch record");
    log.record(format!(
        "session {session_id} repo_url {:?}",
        record.repo_url
    ));
    assert_eq!(
        record.repo_url.as_deref(),
        Some("https://example.invalid/project.git"),
        "log={}",
        log.path.display()
    );
    drop(db);
    for entry in fs::read_dir(temp.path())? {
        let path = entry?.path();
        let is_database = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("rest.sqlite"));
        if !is_database {
            continue;
        }
        let bytes = fs::read(&path)?;
        for secret in ["secret-token", "access_token=secret"] {
            let found = bytes.windows(secret.len()).any(|window| window == secret.as_bytes());
            log.record(format!("{}: {secret} present={found}", path.display()));
            assert!(
                !found,
                "{} stores {secret}; log={}",
                path.display(),
                log.path.display()
            );
        }
    }
    Ok(())
}

/// specs/Session-Analytics.md: "Launch VCS metadata must remove URL credentials
/// before storage." A branch child's launch record is copied from its parent's
/// in-memory session, which still carries the URL the task was created with.
#[tokio::test]
async fn branch_child_launch_record_stores_a_redacted_repo_url() -> anyhow::Result<()> {
    let mut log = TestLog::new("branch-redacted-repo-url");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;

    let server = create_m10_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let mut request = sample_task_request(&workspace, "branch with credentialed remote");
    request.repo.url =
        Some("https://user:secret-token@example.invalid/project.git?access_token=secret".parse()?);
    let task = client.create_task(&request).await?;
    let parent_session_id = task.session_ids.first().expect("session id").clone();
    client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("moment-one".to_string()),
        })
        .await?;
    let branch = client
        .branch_session(
            &parent_session_id,
            &SessionBranchRequest {
                moment_id: Some("moment-one".to_string()),
                name: Some("redacted-child".to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await?;
    server.stop().await;

    let db = ah_local_db::Database::open_sqlite_path(
        &temp.path().join("rest.sqlite"),
        &ah_local_db::PoolConfig::default(),
    )
    .await?;
    let tenant = ah_local_db::TenantContext::default();
    let record = ah_local_db::TaskLaunchParamsStore::new(db.pool(), &tenant)
        .get_by_session(&branch.id)
        .await?
        .expect("child launch record");
    log.record(format!(
        "child {} repo_url {:?}",
        branch.id, record.repo_url
    ));
    assert_eq!(
        record.repo_url.as_deref(),
        Some("https://example.invalid/project.git"),
        "log={}",
        log.path.display()
    );
    Ok(())
}

/// RAR4: a timeline branch carries its parent's transcript over the parent's
/// repositories, so the child row inherits the parent's associated account,
/// repository LLM policy and cumulative history exposure.
#[tokio::test]
async fn branch_child_inherits_the_parents_account_affinity() -> anyhow::Result<()> {
    use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
    let mut log = TestLog::new("branch-inherits-account-affinity");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;

    let server = create_m10_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(&workspace, "branch with affinity"))
        .await?;
    let parent_session_id = task.session_ids.first().expect("session id").clone();

    // The parent's launch bound it to corp-account-a.
    let db = ah_local_db::Database::open_sqlite_path(
        &temp.path().join("rest.sqlite"),
        &ah_local_db::PoolConfig::default(),
    )
    .await?;
    let tenant = ah_local_db::TenantContext::default();
    let sessions = ah_local_db::SessionStore::new(db.pool(), &tenant);
    let mut parent_affinity = SessionAccountAffinity {
        effective_allowed_accounts: Some(vec!["corp-account-a".to_string()]),
        history_exposed_repositories: vec!["repo-company-a".to_string()],
        ..Default::default()
    };
    parent_affinity.bind(
        "corp-account-a",
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        1,
    );
    assert!(sessions.record_account_affinity(&parent_session_id, &parent_affinity).await?);

    client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(parent_session_id.clone()),
            branch_id: None,
            name: Some("moment-one".to_string()),
        })
        .await?;
    let branch = client
        .branch_session(
            &parent_session_id,
            &SessionBranchRequest {
                moment_id: Some("moment-one".to_string()),
                name: Some("affinity-child".to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await?;
    server.stop().await;

    let child = sessions.get(&branch.id).await?.expect("child row");
    log.record(format!(
        "child {} account {:?} lineage {:?}",
        branch.id, child.associated_account, child.account_lineage
    ));
    assert_eq!(
        child.associated_account.as_deref(),
        Some("corp-account-a"),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        child.effective_allowed_accounts,
        Some(vec!["corp-account-a".to_string()])
    );
    assert_eq!(
        child.history_exposed_repositories,
        vec!["repo-company-a".to_string()]
    );
    assert_eq!(
        child.account_lineage.first().map(|entry| entry.reason),
        Some(AccountLineageReason::ForkInherited)
    );
    Ok(())
}

/// A branch has the files its parent's Extensions placed, and no request of its
/// own. So the server refuses to start one whose parent has a third-party
/// Extension; the branch of a parent without one is not refused for that.
#[tokio::test]
async fn a_branch_of_a_session_with_a_third_party_extension_is_refused() -> anyhow::Result<()> {
    use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry};
    use ah_rest_server::{executor::TaskExecutor, models::DatabaseSessionStore};
    use std::sync::Arc;

    let mut log = TestLog::new("branch-of-a-third-party-session");
    let temp = tempfile::tempdir()?;
    let vendor = temp.path().join("home/extensions/vendor");
    fs::create_dir_all(&vendor)?;
    fs::write(
        vendor.join("extension.toml"),
        "name = \"vendor\"\nversion = \"1.0.0\"\ndescription = \"vendor\"\n\n\
         [[skills]]\npath = \"SKILL.md\"\n",
    )?;
    fs::write(vendor.join("SKILL.md"), "a skill")?;
    ah_extensions::provenance::ExtensionProvenance::local_unsigned().write_to_store_dir(&vendor)?;
    // SAFETY: nextest runs each test in a process of its own, and the server,
    // the only other reader, starts below. `AH_BIN` names no program, so the
    // branch that isn't refused starts nothing.
    unsafe {
        std::env::set_var("AH_HOME", temp.path().join("home"));
        std::env::set_var("AH_BIN", temp.path().join("no-ah"));
    }
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;
    let server = create_m10_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let asked = ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name("vendor")],
        ..ExtensionsRequest::default()
    };
    let mut branches = Vec::new();
    for (moment, extensions) in [("with", Some(asked)), ("without", None)] {
        let mut request = sample_task_request(&workspace, "a task with a branch");
        let refused = extensions.is_some();
        request.extensions = extensions;
        let task = client.create_task(&request).await?;
        let parent = task.session_ids.first().expect("session id").clone();
        client
            .create_snapshot(&CreateSnapshotRequest {
                workspace_path: None,
                session_id: Some(parent.clone()),
                branch_id: None,
                name: Some(moment.to_string()),
            })
            .await?;
        let branch = client
            .branch_session(
                &parent,
                &SessionBranchRequest {
                    moment_id: Some(moment.to_string()),
                    name: Some(format!("branch-{moment}")),
                    ..SessionBranchRequest::default()
                },
            )
            .await?;
        branches.push((branch.id, refused));
    }
    server.stop().await;

    let db = Arc::new(
        ah_local_db::Database::open_sqlite_path(
            &temp.path().join("rest.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await?,
    );
    let sessions = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(db, sessions, None);
    for (id, refused) in branches {
        let outcome = executor.start_task(&id).await;
        log.record(format!("{id}: {outcome:?}"));
        let said = outcome.err().map(|error| format!("{error:#}")).unwrap_or_default();
        assert_eq!(
            said.contains("[\"vendor\"] are third-party"),
            refused,
            "the branch of a parent with a third-party Extension: {refused}: {said}"
        );
    }
    Ok(())
}
