// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use agentharborfs_core::AgentHarborFsSnapshotIdentifier;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateSnapshotRequest, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType,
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
        path.push(format!("ah-rest-m7-{name}-{}.log", Uuid::new_v4()));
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
    shutdown: tokio::sync::oneshot::Sender<()>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    /// Stop the server the way a process exit would: through the production
    /// graceful-shutdown path, waiting until it has torn down.
    ///
    /// Aborting the serve task is not enough for a restart in the same
    /// process. The connection tasks `axum::serve` spawned outlive it and keep
    /// the application state, and with it the snapshot service's persistent
    /// AgentHarborFS store, which holds its `store.lock` for as long as it is
    /// open (`AgentHarborFS-Persistence.md`). The restarted server then cannot
    /// open the store ("is owned by another process") and every snapshot call
    /// answers 500.
    async fn stop(self) {
        let _ = self.shutdown.send(());
        self.handle.await.expect("server task should finish cleanly");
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
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer {
        base_url,
        shutdown,
        handle,
    })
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

fn sample_task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "complete REST M7 snapshot task".to_string(),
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

fn copy_dir_all(source: &Path, target: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_all(&source_path, &target_path)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &target_path)?;
        } else if file_type.is_symlink() {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(fs::read_link(&source_path)?, &target_path)?;
            }
        }
    }
    Ok(())
}

fn git_numstat(from: &Path, to: &Path) -> anyhow::Result<(usize, usize, usize)> {
    let output = Command::new("git")
        .arg("diff")
        .arg("--no-index")
        .arg("--numstat")
        .arg(from)
        .arg(to)
        .reliable_output()?;

    assert!(
        output.status.success() || output.status.code() == Some(1),
        "git diff --numstat failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut files_changed = 0usize;
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split('\t');
        files_changed += 1;
        lines_added += parts.next().unwrap_or_default().parse::<usize>().unwrap_or(0);
        lines_removed += parts.next().unwrap_or_default().parse::<usize>().unwrap_or(0);
    }
    Ok((files_changed, lines_added, lines_removed))
}

fn assert_valid_content_id(metadata_content_id: &str, root_hash: &str, size_bytes: u64) {
    let parsed = metadata_content_id
        .parse::<AgentHarborFsSnapshotIdentifier>()
        .expect("valid ah1s snapshot identifier");
    assert_eq!(
        parsed.algorithm,
        AgentHarborFsSnapshotIdentifier::BLAKE3_ALGORITHM
    );
    assert_eq!(parsed.root_hash, root_hash);
    assert_eq!(parsed.size_bytes, Some(size_bytes));
    assert_eq!(parsed.to_string(), metadata_content_id);
}

fn corrupt_persisted_snapshot_hash(recordings_dir: &Path, local_id: &str) -> anyhow::Result<()> {
    let record_path = recordings_dir
        .join("agentharborfs-snapshots")
        .join("records")
        .join(format!("{local_id}.json"));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&record_path)?)?;
    record["content_id"] = serde_json::Value::String(
        "ah1s:b3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:0".to_string(),
    );
    record["root_hash"] = serde_json::Value::String(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
    );
    record["size_bytes"] = serde_json::Value::Number(0u64.into());
    fs::write(record_path, serde_json::to_vec_pretty(&record)?)?;
    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m7_snapshot_diff() -> anyhow::Result<()> {
    let mut log = TestLog::new("snapshot-diff");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("notes.txt"), "alpha\n-- from/file\n")?;

    let midpoint_copy = temp.path().join("midpoint-copy");
    let db_path = temp.path().join("rest.sqlite");
    let recordings_dir = temp.path().join("recordings");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.clone()),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M7 test uses read-only dependencies and should not start task execution"
    );

    let server = start_server(state).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&workspace)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    log.record(format!("task {} session {}", task.task_id, session_id));

    let midpoint = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some("m7-main".to_string()),
            name: Some("midpoint".to_string()),
        })
        .await?;
    copy_dir_all(&workspace, &midpoint_copy)?;

    fs::write(
        workspace.join("notes.txt"),
        "alpha\n++ to/file\nbeta\nliteral from/path to/path a/from/path b/to/path\n",
    )?;
    fs::write(workspace.join("new.txt"), "new file\n")?;

    let final_snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some("m7-main".to_string()),
            name: Some("final".to_string()),
        })
        .await?;
    log.record(format!(
        "midpoint {} {} final {} {}",
        midpoint.id, midpoint.content_id, final_snapshot.id, final_snapshot.content_id
    ));

    assert_valid_content_id(
        &midpoint.content_id,
        &midpoint.root_hash,
        midpoint.size_bytes,
    );
    assert_valid_content_id(
        &final_snapshot.content_id,
        &final_snapshot.root_hash,
        final_snapshot.size_bytes,
    );
    assert_ne!(midpoint.content_id, final_snapshot.content_id);

    let expected = git_numstat(&midpoint_copy, &workspace)?;

    server.stop().await;
    corrupt_persisted_snapshot_hash(&recordings_dir, &midpoint.id)?;
    corrupt_persisted_snapshot_hash(&recordings_dir, &final_snapshot.id)?;

    let restarted_deps = DefaultServerDependencies::new_read_only(config).await?;
    let (restarted_state, restarted_abort_handles) = restarted_deps.into_state_with_abort_handles();
    assert!(
        restarted_abort_handles.is_empty(),
        "restarted M7 test server should not start task execution"
    );
    let restarted = start_server(restarted_state).await?;
    let restarted_client = RestClient::from_url(&restarted.base_url, AuthConfig::default())?;

    let midpoint_after_restart = restarted_client.get_snapshot(&midpoint.id).await?;
    let final_after_restart = restarted_client.get_snapshot(&final_snapshot.id).await?;
    assert_eq!(midpoint_after_restart.content_id, midpoint.content_id);
    assert_eq!(final_after_restart.id, final_snapshot.id);
    assert_eq!(final_after_restart.content_id, final_snapshot.content_id);
    assert_valid_content_id(
        &midpoint_after_restart.content_id,
        &midpoint_after_restart.root_hash,
        midpoint_after_restart.size_bytes,
    );
    assert_valid_content_id(
        &final_after_restart.content_id,
        &final_after_restart.root_hash,
        final_after_restart.size_bytes,
    );
    let final_by_rehashed_content_id =
        restarted_client.get_snapshot(&final_snapshot.content_id).await?;
    assert_eq!(final_by_rehashed_content_id.id, final_snapshot.id);

    let diff = restarted_client
        .diff_snapshots(&final_snapshot.id, &midpoint.content_id)
        .await?;
    assert_eq!(diff.from.id, midpoint.id);
    assert_eq!(diff.to.id, final_snapshot.id);
    assert_eq!(
        (diff.files_changed, diff.lines_added, diff.lines_removed),
        expected
    );
    assert!(diff.diff.contains("+beta"));
    assert!(
        diff.diff.contains("\n+++ to/file\n"),
        "added hunk content that looks like a file header must not be normalized: {}",
        diff.diff
    );
    assert!(
        diff.diff.contains("\n--- from/file\n"),
        "removed hunk content that looks like a file header must not be normalized: {}",
        diff.diff
    );
    assert!(
        diff.diff.contains("+literal from/path to/path a/from/path b/to/path"),
        "diff content should not be rewritten by path normalization: {}",
        diff.diff
    );
    assert!(diff.diff.contains("new.txt"));
    assert!(diff.diff.contains("+new file"));

    let listed = restarted_client
        .list_snapshots(Some(&ah_rest_api_contract::ListSnapshotsQuery {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id.clone()),
            branch_id: Some("m7-main".to_string()),
        }))
        .await?;
    assert_eq!(listed.snapshots.len(), 2);

    let deleted_midpoint = restarted_client.delete_snapshot(&midpoint.content_id).await?;
    assert_eq!(deleted_midpoint.id, midpoint.id);
    assert_eq!(deleted_midpoint.content_id, midpoint.content_id);
    assert!(deleted_midpoint.deleted);
    assert!(restarted_client.get_snapshot(&midpoint.id).await.is_err());
    assert!(
        restarted_client
            .diff_snapshots(&final_snapshot.id, &midpoint.content_id)
            .await
            .is_err()
    );

    let listed_after_midpoint_delete = restarted_client
        .list_snapshots(Some(&ah_rest_api_contract::ListSnapshotsQuery {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id.clone()),
            branch_id: Some("m7-main".to_string()),
        }))
        .await?;
    assert_eq!(listed_after_midpoint_delete.snapshots.len(), 1);
    assert_eq!(
        listed_after_midpoint_delete.snapshots[0].id,
        final_snapshot.id
    );

    let deleted_final = restarted_client.delete_snapshot(&final_snapshot.id).await?;
    assert_eq!(deleted_final.id, final_snapshot.id);
    assert!(restarted_client.get_snapshot(&final_snapshot.id).await.is_err());

    let listed_after_all_deletes = restarted_client
        .list_snapshots(Some(&ah_rest_api_contract::ListSnapshotsQuery {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id),
            branch_id: Some("m7-main".to_string()),
        }))
        .await?;
    assert!(listed_after_all_deletes.snapshots.is_empty());

    restarted.stop().await;
    Ok(())
}
