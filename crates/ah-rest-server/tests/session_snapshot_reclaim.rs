// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics M2 — snapshot disk-footprint accounting + reclamation.
//!
//! Exercises the reclaim REST surface end-to-end against the AgentHarborFS
//! provider (the provider testable in this environment):
//!
//! - `test_pinned_snapshots_not_deletable` — the active snapshot and a
//!   branch point with a live descendant are rejected by the reclaim
//!   operation, and the footprint is unchanged.
//! - `e2e_snapshot_delete_reclaims_disk` — deleting a deletable snapshot
//!   frees its content on disk and lowers the recomputed session footprint.
//!
//! Validates specs/Session-Analytics.md §"Snapshot Disk Accounting
//! & Reclamation".

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateSessionMomentRequest, CreateTaskRequest, OutputConfig,
    ReclaimSessionFsSnapshotsRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionBranchFromMomentRequest, SessionFsSnapshot,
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
        path.push(format!("ah-rest-reclaim-{name}-{}.log", Uuid::new_v4()));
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

async fn create_server(temp: &Path) -> anyhow::Result<RunningServer> {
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
        "reclaim tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

/// Create a session with three snapshots on its timeline: an initial
/// `base`, a named `midpoint` moment, and a `head`. Returns the session
/// id and the `midpoint` moment id.
async fn create_session_with_three_snapshots(
    client: &RestClient,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<(String, String)> {
    fs::write(workspace.join("story.txt"), "base\n")?;
    let task = client.create_task(&sample_task_request(workspace, prompt)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();

    client
        .create_session_fs_snapshot(
            &session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("base".to_string()),
                description: None,
            },
        )
        .await?;

    fs::write(workspace.join("story.txt"), "base\nmidpoint\n")?;
    fs::write(workspace.join("midpoint-only.txt"), "visible at midpoint\n")?;
    let moment = client
        .create_session_moment(
            &session_id,
            &CreateSessionMomentRequest {
                label: Some("named midpoint".to_string()),
                description: None,
                type_: Some("checkpoint".to_string()),
            },
        )
        .await?;

    fs::write(workspace.join("story.txt"), "base\nmidpoint\nhead\n")?;
    fs::write(workspace.join("head-only.txt"), "visible only at head\n")?;
    client
        .create_session_fs_snapshot(
            &session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("head".to_string()),
                description: None,
            },
        )
        .await?;

    Ok((session_id, moment.id))
}

fn sorted_by_ts(mut snapshots: Vec<SessionFsSnapshot>) -> Vec<SessionFsSnapshot> {
    snapshots
        .sort_by(|left, right| left.ts.partial_cmp(&right.ts).unwrap_or(std::cmp::Ordering::Equal));
    snapshots
}

#[tokio::test]
async fn test_pinned_snapshots_not_deletable() -> anyhow::Result<()> {
    let mut log = TestLog::new("pinned-not-deletable");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, midpoint_moment_id) = create_session_with_three_snapshots(
        &client,
        &workspace,
        "session-analytics M2 pinning guard",
    )
    .await?;

    // Fork a child session from the midpoint moment so that snapshot
    // becomes a branch point with a live descendant.
    let branch = client
        .branch_session_from_moment(
            &session_id,
            &SessionBranchFromMomentRequest {
                moment_id: Some(midpoint_moment_id.clone()),
                name: Some("m2-midpoint-child".to_string()),
                injected_message: None,
                ..Default::default()
            },
        )
        .await?;
    let midpoint_snapshot_id = branch.branch.snapshot_id.clone();
    log.record(format!(
        "session {session_id} midpoint snapshot {midpoint_snapshot_id} child {}",
        branch.branch.id
    ));

    let listing = client.list_session_fs_snapshots(&session_id, None).await?;
    let snapshots = sorted_by_ts(listing.snapshots.clone());
    assert_eq!(snapshots.len(), 3, "three timeline snapshots expected");

    let earliest = &snapshots[0];
    let active = snapshots.last().expect("head snapshot");

    // The head (most recent) snapshot is the active one and is pinned.
    assert!(active.pinned, "the active/head snapshot must be pinned");
    assert_eq!(
        active.pinned_reason.as_deref(),
        Some("activeSnapshot"),
        "head snapshot pin reason must be activeSnapshot"
    );

    // The branch point with a live descendant is pinned.
    let branch_point = snapshots
        .iter()
        .find(|snapshot| snapshot.id == midpoint_snapshot_id)
        .expect("midpoint snapshot present on timeline");
    assert!(
        !branch_point.used_in_branches.is_empty(),
        "midpoint snapshot must record the live descendant branch"
    );
    assert!(branch_point.pinned, "a live branch point must be pinned");
    assert_eq!(
        branch_point.pinned_reason.as_deref(),
        Some("liveBranchPoint"),
        "branch point pin reason must be liveBranchPoint"
    );

    // The earliest snapshot is neither active nor a branch point: deletable.
    assert!(
        !earliest.pinned,
        "the earliest, unbranched snapshot must be deletable"
    );

    // Reclaiming the two pinned snapshots must reject both, delete nothing,
    // and leave the footprint unchanged.
    let footprint_before = listing.footprint.clone();
    let response = client
        .reclaim_session_fs_snapshots(
            &session_id,
            &ReclaimSessionFsSnapshotsRequest {
                snapshot_ids: vec![active.id.clone(), midpoint_snapshot_id.clone()],
            },
        )
        .await?;

    assert!(
        response.deleted.is_empty(),
        "no pinned snapshot may be deleted, got {:?}",
        response.deleted
    );
    let mut rejected: HashMap<String, String> = HashMap::new();
    for rejection in &response.rejected {
        rejected.insert(rejection.id.clone(), rejection.reason.clone());
    }
    assert_eq!(
        rejected.get(&active.id).map(String::as_str),
        Some("activeSnapshot")
    );
    assert_eq!(
        rejected.get(&midpoint_snapshot_id).map(String::as_str),
        Some("liveBranchPoint")
    );
    assert_eq!(
        response.footprint, footprint_before,
        "rejecting pinned snapshots must not change the footprint"
    );

    // All three snapshots are still present.
    let after = client.list_session_fs_snapshots(&session_id, None).await?;
    assert_eq!(
        after.snapshots.len(),
        3,
        "pinned snapshots must survive reclaim"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_snapshot_delete_reclaims_disk() -> anyhow::Result<()> {
    let mut log = TestLog::new("delete-reclaims-disk");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, _midpoint_moment_id) = create_session_with_three_snapshots(
        &client,
        &workspace,
        "session-analytics M2 reclaim frees disk",
    )
    .await?;

    let before = client.list_session_fs_snapshots(&session_id, None).await?;
    let snapshots = sorted_by_ts(before.snapshots.clone());
    assert_eq!(snapshots.len(), 3);
    assert_eq!(before.footprint.snapshot_count, 3);

    // The AgentHarborFS provider reports nominal-only figures for content-hashed
    // session snapshots: no reclaimable byte count, and the aggregate is a
    // lower bound rather than authoritative.
    for snapshot in &snapshots {
        assert_eq!(snapshot.provider, "agentharborfs");
        assert_eq!(snapshot.reportability, "nominalOnly");
        assert!(snapshot.reclaimable_bytes.is_none());
        assert!(
            snapshot.nominal_bytes > 0,
            "each snapshot has a nominal size"
        );
    }
    assert!(
        !before.footprint.reclaimable_reportable,
        "nominal-only providers make the reclaimable aggregate non-authoritative"
    );

    // Delete the earliest snapshot (not active, not a branch point).
    let victim = &snapshots[0];
    assert!(!victim.pinned, "earliest snapshot must be deletable");
    let victim_nominal = victim.nominal_bytes;
    log.record(format!(
        "reclaiming snapshot {} nominal={victim_nominal}",
        victim.id
    ));

    let response = client
        .reclaim_session_fs_snapshots(
            &session_id,
            &ReclaimSessionFsSnapshotsRequest {
                snapshot_ids: vec![victim.id.clone()],
            },
        )
        .await?;

    assert_eq!(
        response.deleted,
        vec![victim.id.clone()],
        "the snapshot is reclaimed"
    );
    assert!(response.rejected.is_empty(), "no rejections expected");

    // The recomputed footprint dropped by exactly the freed snapshot.
    assert_eq!(response.footprint.snapshot_count, 2);
    assert_eq!(
        response.footprint.total_nominal_bytes,
        before.footprint.total_nominal_bytes - victim_nominal,
        "footprint must shrink by the reclaimed snapshot's nominal bytes"
    );
    assert!(
        response.footprint.total_nominal_bytes < before.footprint.total_nominal_bytes,
        "reclaiming a snapshot frees disk footprint"
    );

    // A fresh listing agrees: the snapshot is gone and the footprint matches.
    let after = client.list_session_fs_snapshots(&session_id, None).await?;
    assert_eq!(after.snapshots.len(), 2);
    assert!(
        after.snapshots.iter().all(|snapshot| snapshot.id != victim.id),
        "reclaimed snapshot must not reappear"
    );
    assert_eq!(after.footprint, response.footprint);

    server.stop().await;
    Ok(())
}
