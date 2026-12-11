// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration — end-to-end verification through the surfaces a
//! user actually has.
//!
//! The pre-existing `switch_os_handoff` / `switch_os_materialize` /
//! `switch_os_placement` suites import `ah_rest_server`'s modules directly, so
//! they passed while `switch-os` was reachable from nowhere: no REST route, no
//! client call. These tests close exactly that gap — every assertion here is
//! driven over **HTTP against a real bound `ah-rest-server`**:
//!
//! - `e2e_switch_os_rest_migrates_session_to_target` — `POST
//!   /api/v1/sessions/{id}/switch-os` provisions the target, retires the source
//!   lease, materializes the VCS-tracked working tree content-addressed
//!   (`has_blob` local hit ⇒ no transfer; fetched content BLAKE3-verified),
//!   continues the session on the target, and the migrated session then SERVES
//!   THE NEXT TURN there via `POST /api/v1/sessions/{id}/prompt`.
//! - `e2e_switch_os_rest_refuses_when_the_flushed_history_is_not_held` — a
//!   `flushed_seq` the server's history does not reach is refused BEFORE
//!   anything is provisioned, and the session stays on its current executor.
//! - `e2e_switch_os_rest_is_not_implemented_without_wiring` — a deployment with
//!   no provisioning boundary answers `501` rather than pretending to migrate.
//! - `e2e_switch_os_rest_rejects_an_unknown_session` — a session that does not
//!   exist in the caller's tenant is a `404`, not a handoff.
//!
//! # Mocked boundaries
//!
//! Only the boundaries the milestone modules already document as mocked: the
//! substrate provisioning boundary (`TargetExecutorProvisioner`), the cross-host
//! blob transport (`BlobTransport`), the snapshot provider for the continuation's
//! fork, and the process spawn (the `TaskController`). The REST stack, the tenant
//! scoping, the durable `LeaseStore`, the `DatabaseSessionStore`, the real
//! `DiskBlobStore`, the real `git` clean clone, the real `ah-workspace-delta`
//! apply and the real `ProductionResumeMachinery` all run for real.
//!
//! @tag session-leadership-migration
//! @tag switch-os
//! @tag e2e
//! @spec specs/Session-Leadership-Migration.md
//! @spec milestones/Session-Leadership-Migration.milestones.org

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agentharborfs_cas::{BlobOrigin, BlobStore, DiskBlobStore};
use ah_domain_types::OperatingSystem;
use ah_fs_snapshots::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_local_db::{DesiredState, IntendParams, LeaseKind, LeaseState, LeaseStore, TenantContext};
use ah_repo::VcsRepo;
use ah_repo::test_helpers::initialize_git_repo;
use ah_rest_api_contract::{
    SessionEvent, SessionStatus, SwitchOsFence, SwitchOsFencedFile, SwitchOsRequest,
    SwitchOsResponse,
};
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::models::SessionStore;
use ah_rest_server::resume_machinery::ProviderFactory;
use ah_rest_server::switch_os::{ProvisionedTarget, TargetExecutorProvisioner};
use ah_rest_server::switch_os_materialize::{BlobTransport, FencedFile};
use ah_rest_server::switch_os_wiring::{CleanClone, GitCleanClone, SwitchOsWiring};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_workspace_delta::{DeltaConfig, WorkspaceDelta, compute_workspace_delta};
use async_trait::async_trait;
use tokio::sync::Mutex;

// ---------------------------------------------------------------------------
// The mocked boundaries.
// ---------------------------------------------------------------------------

/// The substrate provisioning boundary: records every call and returns a
/// synthetic enrolled target executor id.
#[derive(Default)]
struct RecordingProvisioner {
    provisioned: Mutex<Vec<(String, OperatingSystem, Option<String>)>>,
    torn_down: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl TargetExecutorProvisioner for RecordingProvisioner {
    async fn provision_target(
        &self,
        session_id: &str,
        target_os: OperatingSystem,
        pinned_executor: Option<&str>,
        preferred_host: Option<&str>,
    ) -> Result<ProvisionedTarget, String> {
        self.provisioned.lock().await.push((
            session_id.to_string(),
            target_os,
            pinned_executor.map(str::to_string),
        ));
        let executor_id = pinned_executor
            .map(str::to_string)
            .or_else(|| preferred_host.map(str::to_string))
            .unwrap_or_else(|| format!("fresh-{session_id}-{target_os:?}").to_lowercase());
        Ok(ProvisionedTarget {
            executor_id,
            orchestrator: "tart".to_string(),
        })
    }

    async fn teardown_source(
        &self,
        session_id: &str,
        source_executor: &str,
    ) -> Result<bool, String> {
        self.torn_down
            .lock()
            .await
            .push((session_id.to_string(), source_executor.to_string()));
        Ok(true)
    }
}

/// The cross-host blob transport: serves blobs from a source map and records
/// every fetch, so the test can assert what was — and was NOT — transferred.
struct RecordingTransport {
    blobs: HashMap<String, Vec<u8>>,
    fetched: std::sync::Mutex<Vec<String>>,
}

impl RecordingTransport {
    fn new(blobs: HashMap<String, Vec<u8>>) -> Self {
        Self {
            blobs,
            fetched: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn fetched(&self) -> Vec<String> {
        self.fetched.lock().unwrap().clone()
    }
}

impl BlobTransport for RecordingTransport {
    fn fetch_blob(&self, hash: &str) -> Result<Vec<u8>, String> {
        self.fetched.lock().unwrap().push(hash.to_string());
        self.blobs.get(hash).cloned().ok_or_else(|| format!("no such blob {hash}"))
    }
}

/// A snapshot provider that branches into a real temp directory, so the forker
/// genuinely restores a workspace and regenerates the native session file
/// without requiring ZFS / AgentHarborFS on the test host.
struct TempWorkspaceProvider {
    root: PathBuf,
}

impl FsSnapshotProvider for TempWorkspaceProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }
    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec![],
            metadata: HashMap::new(),
        }
    }
    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
        std::fs::create_dir_all(&self.root).unwrap();
        Ok(PreparedWorkspace {
            exec_path: self.root.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "temp-token".to_string(),
        })
    }
    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots::Result<SnapshotRef> {
        Ok(SnapshotRef {
            id: "temp-snap".to_string(),
            label: label.map(String::from),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        })
    }
    fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots::Result<PathBuf> {
        Ok(self.root.clone())
    }
    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
        std::fs::create_dir_all(&self.root).unwrap();
        Ok(PreparedWorkspace {
            exec_path: self.root.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "temp-token".to_string(),
        })
    }
    fn list_snapshots(&self, _dir: &Path) -> ah_fs_snapshots::Result<Vec<SnapshotInfo>> {
        Ok(vec![])
    }
    fn cleanup(&self, _token: &str) -> ah_fs_snapshots::Result<()> {
        Ok(())
    }
}

/// The process-spawn boundary: the production `BridgeLauncher` calls
/// `launch_resumed_task` on this controller, so recording it here is recording
/// the migrated leader's launch. Once launched, the controller reports a
/// structured-prompt consumer, so a later `POST /sessions/{id}/prompt` routes to
/// the NEW leader and lands in `prompts`.
#[derive(Default)]
struct MigrationController {
    launched: Mutex<Vec<(String, ah_core::AgentLaunchConfig)>>,
    prompts: Mutex<Vec<(String, String)>>,
    live: AtomicBool,
}

#[async_trait]
impl TaskController for MigrationController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn launch_resumed_task(
        &self,
        session_id: &str,
        launch_config: &ah_core::AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        self.launched.lock().await.push((session_id.to_string(), launch_config.clone()));
        self.live.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        if !self.live.load(Ordering::SeqCst) {
            return Err(
                ah_core::structured_prompt::StructuredPromptDeliveryError::unavailable(session_id),
            );
        }
        self.prompts.lock().await.push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Fixtures.
// ---------------------------------------------------------------------------

fn run_git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

/// A real source repo: a base commit tracking two files, plus one unstaged
/// modification carried as a delta layer, plus a NON-VCS scratch file that must
/// never reach the target.
fn build_source_repo(root: &Path) -> (PathBuf, String, WorkspaceDelta) {
    let repo_path = root.join("source");
    std::fs::create_dir_all(&repo_path).unwrap();
    initialize_git_repo(&repo_path).expect("init source repo");
    std::fs::create_dir_all(repo_path.join("src")).unwrap();
    std::fs::write(repo_path.join("src/lib.rs"), b"pub fn base() {}\n").unwrap();
    std::fs::write(repo_path.join("README.md"), b"base readme\n").unwrap();
    run_git(&repo_path, &["add", "."]);
    run_git(&repo_path, &["commit", "-m", "base commit"]);

    let repo = VcsRepo::new(&repo_path).expect("open source repo");
    let base_commit = repo.tip_commit("HEAD").expect("base commit");

    std::fs::write(
        repo_path.join("src/lib.rs"),
        b"pub fn base() {}\npub fn added() {}\n",
    )
    .unwrap();
    std::fs::write(repo_path.join("scratch.tmp"), b"build output, not tracked").unwrap();

    let delta = compute_workspace_delta(&repo, &base_commit, &DeltaConfig::default())
        .expect("compute workspace delta");
    (repo_path, base_commit, delta)
}

fn fenced_file(path: &str, content: &[u8]) -> (FencedFile, SwitchOsFencedFile) {
    use base64::Engine as _;
    let fenced = FencedFile::new(path, content.to_vec());
    let wire = SwitchOsFencedFile {
        path: path.to_string(),
        content_base64: base64::engine::general_purpose::STANDARD.encode(content),
        executable: false,
    };
    (fenced, wire)
}

/// Record enough events that the server "holds" a history of `up_to_seq` frames
/// — i.e. the M0 synchronous flush landed before the handoff was requested.
async fn seed_flushed_history(harness: &RestHarness, session_id: &str, up_to_seq: u64) {
    let existing = harness.session_store.get_session_events(session_id).await.unwrap().len() as u64;
    for i in existing..up_to_seq {
        harness
            .session_store
            .add_session_event(
                session_id,
                SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    format!("frame {i}"),
                    None,
                    1_000 + i,
                ),
            )
            .await
            .unwrap();
    }
}

/// Provision the durable source lease under the canonical
/// `switch-os-{session}-{executor}` id, so the handoff resolves and retires it.
async fn seed_source_lease(harness: &RestHarness, session_id: &str, executor: &str) -> String {
    let lease_id = format!("switch-os-{session_id}-{executor}");
    let store = LeaseStore::new(harness.db.pool());
    store
        .intend(&IntendParams {
            lease_id: lease_id.clone(),
            org_id: TenantContext::default().org_id().as_str().to_string(),
            team_id: None,
            orchestrator: "tart".to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(session_id.to_string()),
            session_group_id: None,
            shard_id: None,
            region: None,
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    store.mark_running(&lease_id, Some(executor)).await.unwrap();
    lease_id
}

struct Fixture {
    /// Kept alive for the duration of the test: dropping it removes the source
    /// repo, the content-addressed store and the materialized target tree.
    _tmp: tempfile::TempDir,
    harness: RestHarness,
    controller: Arc<MigrationController>,
    provisioner: Arc<RecordingProvisioner>,
    transport: Arc<RecordingTransport>,
    base_commit: String,
    delta: WorkspaceDelta,
    lib_hash: String,
    readme_hash: String,
    wire_files: Vec<SwitchOsFencedFile>,
    targets_root: PathBuf,
}

/// Build a server whose switch-os route is wired exactly as a deployment would
/// wire it, with the README blob already present in the target's
/// content-addressed store (so it is a `has_blob` local hit that must not be
/// re-fetched) and the lib.rs blob only reachable across the transport.
async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());

    // The fence carries the base-commit tracked tree; the working modification
    // rides on the delta layer (so each change has one source of truth).
    let (lib, lib_wire) = fenced_file("src/lib.rs", b"pub fn base() {}\n");
    let (readme, readme_wire) = fenced_file("README.md", b"base readme\n");

    let cas_root = tmp.path().join("target-cas");
    let seed = DiskBlobStore::new(&cas_root).expect("open target CAS");
    seed.write_blob(&readme.content, BlobOrigin::Local)
        .expect("seed the README blob");

    let mut source_blobs = HashMap::new();
    source_blobs.insert(lib.blob_hash(), lib.content.clone());
    source_blobs.insert(readme.blob_hash(), readme.content.clone());
    let transport = Arc::new(RecordingTransport::new(source_blobs));
    let provisioner = Arc::new(RecordingProvisioner::default());
    let targets_root = tmp.path().join("targets");
    let fork_root = tmp.path().join("fork");

    let provider_factory: ProviderFactory = {
        let fork_root = fork_root.clone();
        Arc::new(move |_ws: &Path| {
            Ok(Arc::new(TempWorkspaceProvider {
                root: fork_root.clone(),
            }) as _)
        })
    };

    let wiring = Arc::new(
        SwitchOsWiring::new(
            provisioner.clone(),
            transport.clone(),
            Arc::new(GitCleanClone::new(
                source_repo.to_string_lossy().to_string(),
            )) as Arc<dyn CleanClone>,
            cas_root,
            targets_root.clone(),
        )
        .with_resume_provider_factory(provider_factory),
    );

    let controller = Arc::new(MigrationController::default());
    let harness =
        RestHarness::start_with_switch_os(controller.clone() as Arc<dyn TaskController>, wiring)
            .await;

    Fixture {
        _tmp: tmp,
        harness,
        controller,
        provisioner,
        transport,
        base_commit,
        delta: delta.clone(),
        lib_hash: lib.blob_hash(),
        readme_hash: readme.blob_hash(),
        wire_files: vec![lib_wire, readme_wire],
        targets_root,
    }
}

impl Fixture {
    fn fence(&self) -> SwitchOsFence {
        SwitchOsFence {
            base_commit: self.base_commit.clone(),
            files: self.wire_files.clone(),
            delta: Some(serde_json::to_value(&self.delta).expect("encode delta")),
        }
    }

    fn switch_os_url(&self, session_id: &str) -> String {
        format!(
            "{}/api/v1/sessions/{session_id}/switch-os",
            self.harness.rest_url
        )
    }
}

// ---------------------------------------------------------------------------
// The end-to-end migration, driven entirely over HTTP.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_switch_os_rest_migrates_session_to_target() {
    let fx = fixture().await;
    let session_id = fx.harness.create_session().await;
    fx.harness.set_session_status(&session_id, SessionStatus::Running).await;
    // The session's start writes its account handoff (the empty one: the row
    // has no account) into its recording, which a migration requires (FM2
    // Spec Changes record 22).
    fx.harness
        .session_store
        .add_session_event(&session_id, SessionEvent::session_started(1))
        .await
        .unwrap();
    seed_flushed_history(&fx.harness, &session_id, 5).await;
    let source_executor = "linux-exec-1";
    let source_lease_id = seed_source_lease(&fx.harness, &session_id, source_executor).await;

    let request = SwitchOsRequest {
        target_os: OperatingSystem::Windows,
        executor: None,
        source_executor: Some(source_executor.to_string()),
        flushed_seq: 5,
        fenced_snapshot_id: None,
        fence: Some(fx.fence()),
        allow_account_switch: false,
        account_handoff: None,
    };

    let response = reqwest::Client::new()
        .post(fx.switch_os_url(&session_id))
        .json(&request)
        .send()
        .await
        .expect("POST the switch-os handoff");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "the switch-os route must be registered and accept the handoff, got {status}: {body}"
    );
    let outcome: SwitchOsResponse =
        serde_json::from_str(&body).expect("decode the handoff outcome");

    // (1) A fresh target-OS executor was provisioned through the substrate
    //     boundary, and the source was torn down.
    assert_eq!(outcome.target_os, OperatingSystem::Windows);
    assert!(!outcome.target_executor.is_empty());
    let provisioned = fx.provisioner.provisioned.lock().await.clone();
    assert_eq!(provisioned.len(), 1, "exactly one target provision");
    assert_eq!(provisioned[0].1, OperatingSystem::Windows);
    assert_eq!(provisioned[0].2, None, "no pin was requested ⇒ fresh");
    assert_eq!(
        fx.provisioner.torn_down.lock().await.clone(),
        vec![(session_id.clone(), source_executor.to_string())],
        "the source executor was torn down after the handoff"
    );

    // (2) The durable leases moved: a Running lease for the target, the source
    //     retired to Terminated with a terminated goal.
    let leases = LeaseStore::new(fx.harness.db.pool());
    let target_lease = leases.get(&outcome.target_lease_id).await.unwrap().expect("target lease");
    assert_eq!(target_lease.state, LeaseState::Running);
    assert_eq!(
        target_lease.executor_id.as_deref(),
        Some(outcome.target_executor.as_str())
    );
    assert_eq!(
        outcome.retired_source_lease_id.as_deref(),
        Some(source_lease_id.as_str())
    );
    let source_lease = leases.get(&source_lease_id).await.unwrap().expect("source lease");
    assert_eq!(source_lease.desired, DesiredState::Terminated);
    assert_eq!(source_lease.state, LeaseState::Terminated);

    // (3) The working tree was materialized CONTENT-ADDRESSED: the seeded README
    //     blob was a `has_blob` local hit and was NOT re-fetched; the missing
    //     lib.rs blob was fetched and hash-verified.
    let materialization = outcome.materialization.as_ref().expect("materialization evidence");
    assert_eq!(materialization.local_hit_blobs, 1, "README was a local hit");
    assert_eq!(materialization.fetched_blobs, 1, "only lib.rs was fetched");
    assert_eq!(
        materialization.verified_blobs, 1,
        "the fetched blob was verified"
    );
    assert_eq!(
        fx.transport.fetched(),
        vec![fx.lib_hash.clone()],
        "the already-present README blob must NOT cross the transport"
    );
    assert!(
        !fx.transport.fetched().contains(&fx.readme_hash),
        "the presence-skip must not fetch content the target already holds"
    );
    assert!(materialization.snapshot_id.starts_with("ah1s:b3:"));

    // (4) The target holds the EXACT VCS-tracked tree, with the delta layer
    //     applied on top of the clean clone, and nothing outside version control.
    let target_root = fx.targets_root.join(&session_id);
    assert_eq!(
        materialization.workspace_path,
        target_root.display().to_string()
    );
    assert_eq!(
        std::fs::read(target_root.join("src/lib.rs")).unwrap(),
        b"pub fn base() {}\npub fn added() {}\n",
        "tracked file reconstructed with the delta modification"
    );
    assert_eq!(
        std::fs::read(target_root.join("README.md")).unwrap(),
        b"base readme\n"
    );
    assert!(
        !target_root.join("scratch.tmp").exists(),
        "non-VCS files are NOT carried across the migration"
    );
    assert!(
        materialization.delta_layers_applied >= 1,
        "the delta layer was applied"
    );

    // (5) The session CONTINUED on the target: a fresh process was launched
    //     under the same session id with the agent's resume flag, from the
    //     migrated workspace.
    assert!(
        outcome.continued,
        "the session must be resumed on the target"
    );
    let launched = fx.controller.launched.lock().await.clone();
    assert_eq!(launched.len(), 1, "exactly one resumed leader was launched");
    assert_eq!(
        launched[0].0, session_id,
        "adopted under the SAME session id"
    );
    assert!(
        launched[0].1.resume_mode,
        "the new leader launches with the agent's resume flag"
    );

    // (6) The session is observably live on the target through the read API:
    //     Running, and its workspace is the materialized tree.
    let session: serde_json::Value = reqwest::get(format!(
        "{}/api/v1/sessions/{session_id}",
        fx.harness.rest_url
    ))
    .await
    .expect("GET the session")
    .json()
    .await
    .expect("decode the session");
    assert_eq!(session["status"], "running", "got: {session}");
    assert_eq!(
        session["workspace"]["mountPath"],
        serde_json::Value::String(target_root.display().to_string()),
        "the session's workspace is the migrated tree, got: {session}"
    );

    // (7) The leadership-migration event is in the recorded history the user
    //     reads, carrying source/target/OS and the flushed high-water-mark.
    let events = fx
        .harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read the recorded history");
    let migrated = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::SessionLeadershipMigrated(e) => Some(e),
            _ => None,
        })
        .expect("the handoff event is recorded");
    assert_eq!(
        String::from_utf8_lossy(&migrated.source_executor),
        source_executor
    );
    assert_eq!(
        String::from_utf8_lossy(&migrated.target_executor),
        outcome.target_executor
    );
    assert_eq!(String::from_utf8_lossy(&migrated.target_os), "windows");
    assert_eq!(migrated.flushed_seq, 5);

    // (8) The migrated session SERVES THE NEXT TURN on the target: a prompt
    //     posted over HTTP reaches the leader the continuation launched.
    let prompt = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            fx.harness.rest_url
        ))
        .json(&serde_json::json!({ "prompt": "the next turn on target" }))
        .send()
        .await
        .expect("POST the next turn");
    let prompt_status = prompt.status();
    let prompt_body = prompt.text().await.unwrap_or_default();
    assert_eq!(
        prompt_status,
        reqwest::StatusCode::OK,
        "the migrated session must serve the next turn, got {prompt_status}: {prompt_body}"
    );
    let served = fx.controller.prompts.lock().await.clone();
    assert!(
        served
            .iter()
            .any(|(id, message)| id == &session_id && message == "the next turn on target"),
        "the resumed target leader served the next turn, got: {served:?}"
    );

    fx.harness.shutdown();
}

/// A `flushed_seq` the server's recorded history does not reach is refused
/// BEFORE the confirmation point: nothing is provisioned, nothing is retired, and
/// the session is still Running on its current executor.
#[tokio::test]
async fn e2e_switch_os_rest_refuses_when_the_flushed_history_is_not_held() {
    let fx = fixture().await;
    let session_id = fx.harness.create_session().await;
    fx.harness.set_session_status(&session_id, SessionStatus::Running).await;
    seed_flushed_history(&fx.harness, &session_id, 2).await;
    let held = fx.harness.session_store.get_session_events(&session_id).await.unwrap().len() as u64;

    let request = SwitchOsRequest {
        target_os: OperatingSystem::Macos,
        executor: None,
        source_executor: Some("linux-exec-1".to_string()),
        // Claim a high-water-mark the server does not hold — a partial flush.
        flushed_seq: held + 50,
        fenced_snapshot_id: None,
        fence: Some(fx.fence()),
        allow_account_switch: false,
        account_handoff: None,
    };

    let response = reqwest::Client::new()
        .post(fx.switch_os_url(&session_id))
        .json(&request)
        .send()
        .await
        .expect("POST the switch-os handoff");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "a handoff must not be confirmed on a history the server does not hold"
    );

    // Pre-confirmation: the session stays on its current executor.
    assert!(
        fx.provisioner.provisioned.lock().await.is_empty(),
        "nothing may be provisioned before the flushed history is held"
    );
    assert!(
        fx.provisioner.torn_down.lock().await.is_empty(),
        "the source executor must not be torn down"
    );
    assert!(
        fx.controller.launched.lock().await.is_empty(),
        "no leader may be launched on a target"
    );
    let session = fx
        .harness
        .session_store
        .get_session(&session_id)
        .await
        .unwrap()
        .expect("the session still exists");
    assert_eq!(
        session.session.status,
        SessionStatus::Running,
        "the agent continues unaffected on the current executor"
    );
    let events = fx.harness.session_store.get_session_events(&session_id).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, SessionEvent::SessionLeadershipMigrated(_))),
        "no handoff event may be recorded for a refused switch"
    );

    fx.harness.shutdown();
}

/// A deployment that has installed no provisioning boundary answers `501`
/// instead of pretending to migrate.
#[tokio::test]
async fn e2e_switch_os_rest_is_not_implemented_without_wiring() {
    let controller = Arc::new(MigrationController::default());
    let harness = RestHarness::start(controller as Arc<dyn TaskController>).await;
    let session_id = harness.create_session().await;

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/switch-os",
            harness.rest_url
        ))
        .json(&serde_json::json!({ "target_os": "windows", "flushed_seq": 0 }))
        .send()
        .await
        .expect("POST the switch-os handoff");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::NOT_IMPLEMENTED,
        "an unwired deployment must say so rather than silently succeed"
    );

    harness.shutdown();
}

/// A session that does not exist in the caller's tenant is a `404`, not a
/// handoff — the route is tenant-scoped like every other by-id session resource.
#[tokio::test]
async fn e2e_switch_os_rest_rejects_an_unknown_session() {
    let fx = fixture().await;
    let response = reqwest::Client::new()
        .post(fx.switch_os_url("no-such-session"))
        .json(&serde_json::json!({ "target_os": "linux", "flushed_seq": 0 }))
        .send()
        .await
        .expect("POST the switch-os handoff");
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(
        fx.provisioner.provisioned.lock().await.is_empty(),
        "an unknown session must not provision anything"
    );
    fx.harness.shutdown();
}
