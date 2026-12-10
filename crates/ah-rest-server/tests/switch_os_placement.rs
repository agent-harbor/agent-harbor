// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration **M3** — content-addressed presence-skip & fleet
//! placement (optimization) verification tests.
//!
//! These are the two named M3 verification tests. M3 is a *pure performance*
//! optimization layered on M2: correctness must be IDENTICAL whether or not the
//! target already holds the fenced snapshot, and the fast case must resolve to the
//! **same** M2 `has_blob`/verified-import seam — not a parallel promotion path.
//!
//! They exercise the REAL machinery end-to-end:
//!
//! - the real M1 [`SwitchOsOrchestrator`] runs the handoff against a real
//!   file-backed `DatabaseSessionStore` + durable `LeaseStore`, with the M3
//!   fleet-placement + teardown snapshot-publish seams wired via
//!   [`SwitchOsOrchestrator::with_fleet_optimization`];
//! - the real M2 [`WorkingTreeMaterializer`] reconstructs the working tree on the
//!   chosen host against a real content-addressed store
//!   ([`agentharborfs_cas::DiskBlobStore`]) with its real `has_blob` presence-skip and
//!   verified import, and the real `ah-workspace-delta` apply path;
//! - a real git repo provides the base commit + the VCS delta.
//!
//! The **only** mocked boundaries are the network/substrate seams the M2/M3 brief
//! permits: the cross-host blob transport ([`BlobTransport`]) and the
//! provisioning/fleet substrate (`TargetExecutorProvisioner` + the `FleetPlacement`
//! fleet-directory query + the `SnapshotPublisher` publish surface). Crucially,
//! those fleet doubles are backed by a **real** `DiskBlobStore`, so the publish
//! writes the very blobs `has_blob` later reports present, and placement's
//! "host holds the snapshot" answer is the exact same content-addressed check M2
//! consumes. Real VM/cloud is NOT required.
//!
//! @tag session-leadership-migration
//! @tag switch-os
//! @spec milestones/Session-Leadership-Migration.milestones.org

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use agentharborfs_cas::{BlobOrigin, BlobStore, DiskBlobStore, SnapshotId};
use ah_domain_types::OperatingSystem;
use ah_local_db::{Database, PoolConfig, TenantContext};
use ah_repo::VcsRepo;
use ah_repo::test_helpers::initialize_git_repo;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionStatus,
};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::switch_os::{
    AllowAllSwitchOsPolicy, FleetPlacement, ProvisionedTarget, SnapshotPublisher,
    SwitchOsOrchestrator, SwitchOsRequest, TargetExecutorProvisioner,
};
use ah_rest_server::switch_os_materialize::{
    BlobTransport, FencedFile, FencedSnapshot, MaterializeEvidence, WorkingTreeMaterializer,
};
use ah_workspace_delta::{DeltaConfig, WorkspaceDelta, compute_workspace_delta};
use async_trait::async_trait;

// ---------------------------------------------------------------------------
// Fleet doubles — the mocked substrate, all backed by a REAL DiskBlobStore so
// placement/publish speak the exact same content-addressed language as M2.
// ---------------------------------------------------------------------------

/// A single host in the (mocked) fleet directory: an executor id plus the
/// content-addressed store that host holds. A synced follower's host is modeled by
/// pre-seeding its CAS with the fenced snapshot's blobs.
struct FleetHost {
    executor_id: String,
    cas: Arc<DiskBlobStore>,
    /// The blob hashes this host is known to hold for the migrating session's
    /// fence (the fleet directory's presence index — resolved from the real CAS).
    fence_blobs: Vec<String>,
}

/// A mocked fleet directory. `preferred_host` prefers a host whose CAS already
/// holds ALL of the fenced snapshot's blobs — i.e. the same `has_blob` presence
/// M2 consumes. Records the decision so the test can assert it.
struct FleetDirectory {
    hosts: Vec<FleetHost>,
    fence_blob_hashes: Vec<String>,
    chosen: Mutex<Vec<Option<String>>>,
}

impl FleetDirectory {
    fn preferred(&self) -> Option<String> {
        // A host is a placement candidate iff it already holds every fence blob
        // (`has_blob` over the host's real CAS) — the same presence check M2 uses.
        self.hosts
            .iter()
            .find(|h| {
                self.fence_blob_hashes.iter().all(|hash| {
                    h.fence_blobs.contains(hash) && h.cas.has_blob(hash).unwrap_or(false)
                })
            })
            .map(|h| h.executor_id.clone())
    }

    fn cas_for(&self, executor_id: &str) -> Arc<DiskBlobStore> {
        self.hosts
            .iter()
            .find(|h| h.executor_id == executor_id)
            .map(|h| h.cas.clone())
            .expect("host in fleet directory")
    }
}

impl FleetPlacement for FleetDirectory {
    fn preferred_host(
        &self,
        _session_id: &str,
        _target_os: OperatingSystem,
        _snapshot_id: &SnapshotId,
    ) -> Option<String> {
        let choice = self.preferred();
        self.chosen.lock().unwrap().push(choice.clone());
        choice
    }
}

/// Provisioner that honors the pin, then the M3 placement preference, then a fresh
/// id. Records the preferred_host it received.
struct PlacementProvisioner {
    fresh_host: String,
    saw_preferred: Mutex<Vec<Option<String>>>,
}

#[async_trait]
impl TargetExecutorProvisioner for PlacementProvisioner {
    async fn provision_target(
        &self,
        _session_id: &str,
        _target_os: OperatingSystem,
        pinned_executor: Option<&str>,
        preferred_host: Option<&str>,
    ) -> Result<ProvisionedTarget, String> {
        self.saw_preferred.lock().unwrap().push(preferred_host.map(str::to_string));
        let executor_id = pinned_executor
            .map(str::to_string)
            .or_else(|| preferred_host.map(str::to_string))
            .unwrap_or_else(|| self.fresh_host.clone());
        Ok(ProvisionedTarget {
            executor_id,
            orchestrator: "tart".to_string(),
        })
    }

    async fn teardown_source(
        &self,
        _session_id: &str,
        _source_executor: &str,
    ) -> Result<bool, String> {
        Ok(true)
    }
}

/// The teardown snapshot-publisher: writes the previous leader's final fenced
/// snapshot blobs into a target fleet CAS, so a future host recognizes the content
/// via `has_blob`. Backed by a real `DiskBlobStore` — the produced blobs are the
/// very ones the presence-skip later reports present.
struct CasPublisher {
    /// The source (previous leader's) blobs, keyed by hash.
    source_blobs: HashMap<String, Vec<u8>>,
    /// The fleet CAS to publish into (the store other hosts consult).
    fleet_cas: Arc<DiskBlobStore>,
    published: Mutex<usize>,
}

#[async_trait]
impl SnapshotPublisher for CasPublisher {
    async fn publish_fenced_snapshot(
        &self,
        _session_id: &str,
        _snapshot_id: &SnapshotId,
    ) -> Result<usize, String> {
        let mut newly = 0usize;
        for (hash, bytes) in &self.source_blobs {
            if !self.fleet_cas.has_blob(hash).map_err(|e| e.to_string())? {
                self.fleet_cas.write_blob(bytes, BlobOrigin::Local).map_err(|e| e.to_string())?;
                newly += 1;
            }
        }
        *self.published.lock().unwrap() += newly;
        Ok(newly)
    }
}

/// The mocked cross-host blob transport (records fetches). Backs M2's fetch of any
/// content the chosen host is missing.
struct RecordingTransport {
    blobs: HashMap<String, Vec<u8>>,
    fetched: Mutex<Vec<String>>,
}

impl RecordingTransport {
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

// ---------------------------------------------------------------------------
// Shared scaffolding (git repo, clean clone, session store).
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

/// Build a source git repo with a base commit tracking two files plus an unstaged
/// modification. Returns (repo_path, base_commit, computed_delta).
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
    let delta = compute_workspace_delta(&repo, &base_commit, &DeltaConfig::default())
        .expect("compute workspace delta");
    (repo_path, base_commit, delta)
}

/// A pristine `git clone` checked out at `base_commit` (the reuse of the clean-clone
/// materialization seam).
fn clean_clone_from(source: &Path, base_commit: &str, target: &Path) -> Result<(), String> {
    let source_url = source.to_string_lossy().to_string();
    let status = Command::new("git")
        .args(["clone", "--quiet", &source_url])
        .arg(target)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("git clone failed".to_string());
    }
    run_git(target, &["checkout", "--quiet", base_commit]);
    run_git(target, &["clean", "-fdx"]);
    Ok(())
}

fn make_task_request() -> CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "do the work".into(),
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
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

async fn open_db() -> (tempfile::TempDir, Arc<Database>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let db = Database::open(&url, &PoolConfig::default()).await.expect("open db");
    (dir, Arc::new(db))
}

/// A Live session whose start was announced.
async fn seed_live_session(store: &DatabaseSessionStore) -> String {
    let ids = store.create_session(&make_task_request()).await.expect("create session");
    let session_id = ids.into_iter().next().expect("one session id");
    let mut internal = store.get_session(&session_id).await.unwrap().unwrap();
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    // The session's start writes its account handoff (here the empty one: the
    // row has no account) into its recording, which a migration requires
    // (FM2 Spec Changes record 22).
    store
        .add_session_event(&session_id, SessionEvent::session_started(1))
        .await
        .unwrap();
    session_id
}

async fn seed_flushed_history(store: &DatabaseSessionStore, session_id: &str, up_to_seq: u64) {
    let existing = store.get_session_events(session_id).await.unwrap().len() as u64;
    for i in existing..up_to_seq {
        store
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

/// The fenced VCS-tracked tree for the test repo (base-commit tracked content; the
/// working modification is carried by the delta layer).
fn fence_files() -> (FencedFile, FencedFile) {
    (
        FencedFile::new("src/lib.rs", b"pub fn base() {}\n".to_vec()),
        FencedFile::new("README.md", b"base readme\n".to_vec()),
    )
}

/// Materialize the working tree on `host_cas` (the chosen host's real CAS) via the
/// REAL M2 materializer. Returns (evidence, transport-fetches, target_root).
fn materialize_on_host(
    fence: &FencedSnapshot,
    host_cas: Arc<DiskBlobStore>,
    source_repo: &Path,
    target_root: &Path,
) -> (MaterializeEvidence, Vec<String>, Arc<RecordingTransport>) {
    let (lib, readme) = fence_files();
    // The source host (behind the mocked transport) holds every tracked blob.
    let mut source_blobs = HashMap::new();
    source_blobs.insert(lib.blob_hash(), lib.content.clone());
    source_blobs.insert(readme.blob_hash(), readme.content.clone());
    let transport = Arc::new(RecordingTransport {
        blobs: source_blobs,
        fetched: Mutex::new(Vec::new()),
    });
    let materializer = WorkingTreeMaterializer::new(host_cas, transport.clone());
    let source = source_repo.to_path_buf();
    let evidence = materializer
        .materialize(fence, target_root, move |commit, root| {
            clean_clone_from(&source, commit, root)
        })
        .expect("materialize the VCS-tracked working tree on the chosen host");
    let fetched = transport.fetched();
    (evidence, fetched, transport)
}

/// The materialized working-tree content, as a stable comparable map. Proves two
/// runs produced an IDENTICAL tree regardless of presence.
fn tree_snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for rel in ["src/lib.rs", "README.md"] {
        out.push((rel.to_string(), std::fs::read(root.join(rel)).unwrap()));
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// M3 verification tests.
// ---------------------------------------------------------------------------

/// M3 verification `e2e_switch_os_skips_transfer_when_snapshot_present`:
///
/// Launching the new leader on a host that ALREADY holds the fenced snapshot
/// performs ZERO blob fetches while producing an identical, verified working tree.
/// The whole handoff runs for real: the M1 orchestrator picks the follower's host
/// via the M3 placement preference (because that host's real CAS already holds the
/// fence blobs), then the REAL M2 materializer runs on that host's CAS and finds
/// everything present — a pure local-hit no-op transfer.
#[tokio::test]
async fn e2e_switch_os_skips_transfer_when_snapshot_present() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());
    let (lib, readme) = fence_files();
    let fence = FencedSnapshot {
        base_commit: base_commit.clone(),
        files: vec![lib.clone(), readme.clone()],
        delta,
    };
    let snapshot_id = fence.snapshot_id();
    let fence_hashes = vec![lib.blob_hash(), readme.blob_hash()];

    // A synced follower's host whose REAL CAS already holds the whole fence.
    let follower_cas = Arc::new(DiskBlobStore::new(tmp.path().join("follower-cas")).unwrap());
    follower_cas.write_blob(&lib.content, BlobOrigin::Local).unwrap();
    follower_cas.write_blob(&readme.content, BlobOrigin::Local).unwrap();
    // A fresh host whose CAS is empty (holds nothing).
    let fresh_cas = Arc::new(DiskBlobStore::new(tmp.path().join("fresh-cas")).unwrap());

    let fleet = Arc::new(FleetDirectory {
        hosts: vec![
            FleetHost {
                executor_id: "follower-win-1".to_string(),
                cas: follower_cas.clone(),
                fence_blobs: fence_hashes.clone(),
            },
            FleetHost {
                executor_id: "fresh-win-9".to_string(),
                cas: fresh_cas.clone(),
                fence_blobs: vec![],
            },
        ],
        fence_blob_hashes: fence_hashes.clone(),
        chosen: Mutex::new(Vec::new()),
    });

    let publisher = Arc::new(CasPublisher {
        source_blobs: HashMap::new(),
        fleet_cas: fresh_cas.clone(),
        published: Mutex::new(0),
    });
    let provisioner = Arc::new(PlacementProvisioner {
        fresh_host: "fresh-win-9".to_string(),
        saw_preferred: Mutex::new(Vec::new()),
    });

    // --- Run the REAL M1 handoff with M3 optimization wired. ------------------
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = seed_live_session(&store).await;
    seed_flushed_history(&store, &session_id, 3).await;

    let orch = SwitchOsOrchestrator::new(
        db.pool().clone(),
        store.clone() as Arc<dyn SessionStore>,
        TenantContext::default(),
        Arc::new(AllowAllSwitchOsPolicy),
        provisioner.clone(),
    )
    .with_fleet_optimization(fleet.clone(), publisher.clone());

    let outcome = orch
        .handle_switch_os(SwitchOsRequest {
            session_id: session_id.clone(),
            source_executor: Some("linux-leader-0".to_string()),
            target_os: OperatingSystem::Windows,
            pinned_executor: None,
            flushed_seq: 3,
            fenced_snapshot_id: Some(snapshot_id.clone()),
            allow_account_switch: false,
            account_handoff: None,
        })
        .await
        .expect("handoff succeeds");

    // Placement preferred the follower's host (it already holds the fence).
    assert_eq!(
        outcome.preferred_host.as_deref(),
        Some("follower-win-1"),
        "the server preferred the host that already holds the fenced snapshot"
    );
    assert_eq!(
        outcome.target_executor, "follower-win-1",
        "the new leader launches on the snapshot-holding host"
    );
    assert_eq!(
        provisioner.saw_preferred.lock().unwrap().as_slice(),
        &[Some("follower-win-1".to_string())],
        "the placement preference was passed to provisioning"
    );

    // --- The REAL M2 materialization on the chosen host is a cache hit. -------
    let chosen_cas = fleet.cas_for(&outcome.target_executor);
    let target_root = tmp.path().join("target-present");
    let (evidence, fetched, _t) =
        materialize_on_host(&fence, chosen_cas, &source_repo, &target_root);

    assert_eq!(
        evidence.fetched_blobs, 0,
        "launching on the snapshot-holding host fetches ZERO blobs"
    );
    assert!(
        fetched.is_empty(),
        "no blob was transferred across the network for a present snapshot, got: {fetched:?}"
    );
    assert_eq!(
        evidence.local_hit_blobs, 2,
        "both tracked blobs are content-addressed local hits"
    );
    assert_eq!(evidence.snapshot_id, snapshot_id.to_string());

    // The working tree is fully, correctly reconstructed (delta applied on top).
    assert_eq!(
        std::fs::read(target_root.join("src/lib.rs")).unwrap(),
        b"pub fn base() {}\npub fn added() {}\n"
    );
    assert_eq!(
        std::fs::read(target_root.join("README.md")).unwrap(),
        b"base readme\n"
    );
}

/// M3 verification `test_switch_os_correctness_independent_of_presence`:
///
/// The migrated working tree is IDENTICAL whether the target started with the
/// snapshot present or absent. Both cases run the SAME real M2 materializer through
/// the SAME `has_blob`/verified-import seam; the only difference is how much the
/// presence-skip already covers. Asserts (a) identical reconstructed trees and
/// (b) the present case fetched strictly fewer blobs (zero) than the absent case.
#[tokio::test]
async fn test_switch_os_correctness_independent_of_presence() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());
    let (lib, readme) = fence_files();
    let fence = FencedSnapshot {
        base_commit: base_commit.clone(),
        files: vec![lib.clone(), readme.clone()],
        delta,
    };
    let snapshot_id = fence.snapshot_id();
    let fence_hashes = vec![lib.blob_hash(), readme.blob_hash()];

    // === Case A: PRESENT ===================================================
    // A synced follower's host holds the whole fence. The teardown-publish from a
    // PRIOR migration is what populated this host's CAS; model that by publishing
    // the previous leader's blobs into it before the migration, then asserting the
    // publish is the producer of the presence M2 later consumes.
    let present_cas = Arc::new(DiskBlobStore::new(tmp.path().join("present-cas")).unwrap());
    let mut source_blobs = HashMap::new();
    source_blobs.insert(lib.blob_hash(), lib.content.clone());
    source_blobs.insert(readme.blob_hash(), readme.content.clone());
    let publisher = CasPublisher {
        source_blobs: source_blobs.clone(),
        fleet_cas: present_cas.clone(),
        published: Mutex::new(0),
    };
    // The previous leader's teardown publishes its final fenced snapshot into the
    // fleet CAS — the exact producer side of the presence-skip.
    let published = publisher
        .publish_fenced_snapshot(&snapshot_id.to_string(), &snapshot_id)
        .await
        .expect("publish fenced snapshot on teardown");
    assert_eq!(
        published, 2,
        "teardown published both fence blobs into the content-addressed store"
    );
    for hash in &fence_hashes {
        assert!(
            present_cas.has_blob(hash).unwrap(),
            "after teardown-publish the host recognizes the fence content via has_blob"
        );
    }

    let present_root = tmp.path().join("present-target");
    let (present_ev, present_fetched, _pt) =
        materialize_on_host(&fence, present_cas, &source_repo, &present_root);

    // === Case B: ABSENT ===================================================
    // A fresh host whose CAS is empty — M2 must fetch+verify everything.
    let absent_cas = Arc::new(DiskBlobStore::new(tmp.path().join("absent-cas")).unwrap());
    let absent_root = tmp.path().join("absent-target");
    let (absent_ev, absent_fetched, _at) =
        materialize_on_host(&fence, absent_cas.clone(), &source_repo, &absent_root);

    // --- Correctness is IDENTICAL regardless of presence. --------------------
    assert_eq!(
        tree_snapshot(&present_root),
        tree_snapshot(&absent_root),
        "the migrated working tree is identical whether the snapshot was present or absent"
    );
    assert_eq!(
        present_ev.snapshot_id, absent_ev.snapshot_id,
        "both cases materialized the same content-addressed identity"
    );
    // Both continued from the SAME content-addressed import seam: everything used
    // is either a local hit or a hash-verified fetch (never unverified).
    assert_eq!(
        present_ev.verified_blobs, present_ev.fetched_blobs,
        "present case: every fetched blob was verified"
    );
    assert_eq!(
        absent_ev.verified_blobs, absent_ev.fetched_blobs,
        "absent case: every fetched blob was verified"
    );

    // --- The present case fetched strictly FEWER (zero) blobs. ---------------
    assert_eq!(
        present_ev.fetched_blobs, 0,
        "present case fetched zero blobs"
    );
    assert!(
        present_fetched.is_empty(),
        "present case transferred nothing"
    );
    assert_eq!(
        absent_ev.fetched_blobs, 2,
        "absent case fetched both blobs across the transport"
    );
    assert!(
        present_ev.fetched_blobs < absent_ev.fetched_blobs,
        "the present case is a strict optimization over the absent case: {} < {}",
        present_ev.fetched_blobs,
        absent_ev.fetched_blobs
    );
    assert_eq!(
        absent_fetched.len(),
        2,
        "the absent host transferred exactly the two missing blobs"
    );

    // After the absent case, the host genuinely holds the verified content — the
    // SAME state the present case started in, proving the fast path is just a
    // pre-populated version of the one import (no separate promotion path).
    for hash in &fence_hashes {
        assert!(
            absent_cas.has_blob(hash).unwrap(),
            "the absent host now holds the verified fetched content"
        );
    }
}
