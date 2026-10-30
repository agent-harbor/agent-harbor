// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration **M2** — content-addressed working-tree
//! materialization & continuation verification tests.
//!
//! These are the two named M2 verification tests. They exercise the real
//! materialization LOGIC end-to-end:
//!
//! - a **real git repo** provides the base commit + the VCS delta,
//! - a **real content-addressed store** ([`agentharborfs_cas::DiskBlobStore`]) provides
//!   the `has_blob` presence-skip and verified import,
//! - the **real `ah-workspace-delta` apply** path carries the delta layers, and
//! - the **real [`ProductionResumeMachinery`]** continues the session on the
//!   target under the same session id.
//!
//! The **only** mocked boundary is the cross-host blob transport
//! ([`BlobTransport`], backed here by an in-memory source CAS) and the final
//! process spawn ([`ResumeLauncher`]) — exactly the network/substrate seams the
//! M2 brief permits mocking, per `docs/contributors/Designing-Automated-Tests.md`
//! (mock only the network boundary; use real CAS/blob-store + real delta logic
//! in-process). Real VM/cloud is NOT required.
//!
//! @tag session-leadership-migration
//! @tag switch-os
//! @spec milestones/Session-Leadership-Migration.milestones.org

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use agentharborfs_cas::{BlobOrigin, BlobStore, DiskBlobStore};
use ah_core::AgentLaunchConfig;
use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata,
};
use ah_fs_snapshots::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_repo::VcsRepo;
use ah_repo::test_helpers::initialize_git_repo;
use ah_rest_server::resume_machinery::{
    ProductionResumeMachinery, ProviderFactory, ResumeContext, ResumeLauncher,
};
use ah_rest_server::switch_os_materialize::{
    BlobTransport, FencedFile, FencedSnapshot, MaterializeError, WorkingTreeMaterializer,
};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{RunningAgentResult, SharedRunningAgent};
use ah_workspace_delta::{DeltaConfig, WorkspaceDelta, compute_workspace_delta};
use async_trait::async_trait;
use mock_agent::MockAgentSessionWriter;

struct FailureLog(PathBuf);

impl Drop for FailureLog {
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

fn test_log(name: &str) -> PathBuf {
    let directory = Path::new("target/test-logs/ah-rest-server-switch-os");
    std::fs::create_dir_all(directory).expect("create switch-OS test log directory");
    let path = directory.join(format!(
        "{name}-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos()
    ));
    std::fs::write(&path, format!("switch-OS regression: {name}\n"))
        .expect("write switch-OS test log");
    path
}

/// In-memory cross-host blob transport (the mocked boundary). Serves blobs from a
/// source CAS map and records every fetch so the test can assert what was — and
/// crucially was NOT — transferred.
struct InMemoryBlobTransport {
    blobs: HashMap<String, Vec<u8>>,
    fetched: Mutex<Vec<String>>,
}

impl InMemoryBlobTransport {
    fn new(blobs: HashMap<String, Vec<u8>>) -> Self {
        Self {
            blobs,
            fetched: Mutex::new(Vec::new()),
        }
    }

    fn fetched(&self) -> Vec<String> {
        self.fetched.lock().unwrap().clone()
    }
}

impl BlobTransport for InMemoryBlobTransport {
    fn fetch_blob(&self, hash: &str) -> Result<Vec<u8>, String> {
        self.fetched.lock().unwrap().push(hash.to_string());
        self.blobs.get(hash).cloned().ok_or_else(|| format!("no such blob {hash}"))
    }
}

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

/// Build a source git repo with a base commit that tracks two files, plus one
/// unstaged modification, and return (repo_path, base_commit, computed_delta).
fn build_source_repo(root: &Path) -> (PathBuf, String, WorkspaceDelta) {
    let repo_path = root.join("source");
    std::fs::create_dir_all(&repo_path).unwrap();
    initialize_git_repo(&repo_path).expect("init source repo");

    // Base commit: two tracked files.
    std::fs::create_dir_all(repo_path.join("src")).unwrap();
    std::fs::write(repo_path.join("src/lib.rs"), b"pub fn base() {}\n").unwrap();
    std::fs::write(repo_path.join("README.md"), b"base readme\n").unwrap();
    run_git(&repo_path, &["add", "."]);
    run_git(&repo_path, &["commit", "-m", "base commit"]);

    let repo = VcsRepo::new(&repo_path).expect("open source repo");
    let base_commit = repo.tip_commit("HEAD").expect("base commit");

    // An unstaged modification to a tracked file — carried as a delta layer.
    std::fs::write(
        repo_path.join("src/lib.rs"),
        b"pub fn base() {}\npub fn added() {}\n",
    )
    .unwrap();

    let delta = compute_workspace_delta(&repo, &base_commit, &DeltaConfig::default())
        .expect("compute workspace delta");

    (repo_path, base_commit, delta)
}

/// A `git clone` of the source repo checked out at `base_commit` — a pristine,
/// VCS-tracked-only checkout. This is the reuse of the clean-clone materialization
/// seam (`ah-starting-point`'s `create_clean_clone` produces exactly such a
/// pristine tree); the test performs the equivalent clean checkout directly so no
/// non-VCS state can leak into the target.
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
    // A clean checkout: no untracked, no build outputs.
    run_git(target, &["clean", "-fdx"]);
    Ok(())
}

/// M2 verification `e2e_switch_os_working_tree_transferred_vcs_only`:
///
/// The target reconstructs the EXACT VCS-tracked working tree — a non-VCS file
/// present on the source is NOT carried — fetching ONLY content it is missing and
/// verifying everything it fetches against its BLAKE3 hash. Concretely:
///   - a blob already present via `has_blob` is NOT re-fetched (local hit),
///   - a fetched blob is hash-verified,
///   - a non-VCS scratch file never appears on the target.
#[test]
fn e2e_switch_os_working_tree_transferred_vcs_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());

    // A NON-VCS scratch file on the source: it must never be carried to the target
    // (only version-controlled state migrates).
    std::fs::write(
        source_repo.join("scratch.tmp"),
        b"build output, not tracked",
    )
    .unwrap();

    // The fenced VCS-tracked tree, captured content-addressed. This is the base
    // commit's tracked tree — the content the clean-clone reproduces and whose
    // blobs the content-addressed import fetches/verifies. The unstaged working
    // modification (`added()`) is carried on top by the delta layer, NOT by the
    // fence-file blobs; that keeps a single source of truth for each change and
    // lets the delta apply cleanly onto the freshly cloned base.
    let lib = FencedFile::new("src/lib.rs", b"pub fn base() {}\n".to_vec());
    let readme = FencedFile::new("README.md", b"base readme\n".to_vec());
    let fence = FencedSnapshot {
        base_commit: base_commit.clone(),
        files: vec![lib.clone(), readme.clone()],
        delta,
    };

    // Deliverable 1: the fence is identified by the EXISTING BLAKE3 SnapshotId.
    assert!(fence.snapshot_id().as_str().starts_with("ah1s:b3:"));

    // The target's real content-addressed store. Seed it with the README blob so
    // that blob is already present (a `has_blob` local hit that must NOT be
    // re-fetched) — models a target that was a synced follower's host holding
    // part of the snapshot.
    let target_cas = Arc::new(DiskBlobStore::new(tmp.path().join("target-cas")).unwrap());
    target_cas.write_blob(&readme.content, BlobOrigin::Local).unwrap();

    // The source host's CAS (behind the mocked transport) holds every tracked
    // blob, but only the missing ones may ever be fetched.
    let mut source_blobs = HashMap::new();
    source_blobs.insert(lib.blob_hash(), lib.content.clone());
    source_blobs.insert(readme.blob_hash(), readme.content.clone());
    let transport = Arc::new(InMemoryBlobTransport::new(source_blobs));

    let materializer = WorkingTreeMaterializer::new(target_cas.clone(), transport.clone());
    let target_root = tmp.path().join("target");
    let source_for_clone = source_repo.clone();
    let evidence = materializer
        .materialize(&fence, &target_root, move |commit, root| {
            clean_clone_from(&source_for_clone, commit, root)
        })
        .expect("materialize the VCS-tracked working tree");

    // (1) The README blob was already present ⇒ a local hit, NOT re-fetched.
    assert_eq!(
        evidence.local_hit_blobs, 1,
        "README was a has_blob local hit"
    );
    assert_eq!(
        transport.fetched(),
        vec![lib.blob_hash()],
        "only the missing lib.rs blob was fetched; the present README blob was NOT re-fetched"
    );

    // (2) The fetched blob was verified against its content hash.
    assert_eq!(evidence.fetched_blobs, 1, "exactly one blob fetched");
    assert_eq!(
        evidence.verified_blobs, 1,
        "the fetched blob is hash-verified"
    );

    // After materialization the target genuinely holds the content it fetched.
    assert!(
        target_cas.has_blob(&lib.blob_hash()).unwrap(),
        "the verified fetched blob is now stored locally"
    );

    // (3) The EXACT VCS-tracked working tree is reconstructed, with the delta layer
    //     applied on top of the clean base.
    assert_eq!(
        std::fs::read(target_root.join("src/lib.rs")).unwrap(),
        b"pub fn base() {}\npub fn added() {}\n",
        "tracked file reconstructed with the delta modification"
    );
    assert_eq!(
        std::fs::read(target_root.join("README.md")).unwrap(),
        b"base readme\n"
    );

    // (4) The non-VCS scratch file is ABSENT on the target — only version-controlled
    //     state was carried.
    assert!(
        !target_root.join("scratch.tmp").exists(),
        "non-VCS files are NOT carried across the migration"
    );
}

/// A materializer whose transport refuses every fetch — used to prove that when
/// the target already holds the WHOLE snapshot, materialization performs zero
/// fetches (pure local hits) and still succeeds.
#[test]
fn switch_os_all_present_performs_zero_fetches() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());
    // Fence files carry the base-commit tracked tree; the working modification is
    // carried by the delta layer (see the vcs-only test for the rationale).
    let lib = FencedFile::new("src/lib.rs", b"pub fn base() {}\n".to_vec());
    let readme = FencedFile::new("README.md", b"base readme\n".to_vec());

    let target_cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());
    target_cas.write_blob(&lib.content, BlobOrigin::Local).unwrap();
    target_cas.write_blob(&readme.content, BlobOrigin::Local).unwrap();

    // A transport that would error on any fetch — so a fetch would fail the test.
    struct RefusingTransport;
    impl BlobTransport for RefusingTransport {
        fn fetch_blob(&self, hash: &str) -> Result<Vec<u8>, String> {
            Err(format!("unexpected fetch of {hash}"))
        }
    }

    let fence = FencedSnapshot {
        base_commit: base_commit.clone(),
        files: vec![lib, readme],
        delta,
    };
    let materializer = WorkingTreeMaterializer::new(target_cas, Arc::new(RefusingTransport));
    let evidence = materializer
        .materialize(&fence, &tmp.path().join("target"), move |commit, root| {
            clean_clone_from(&source_repo, commit, root)
        })
        .expect("all-present materialization is a pure local-hit no-op transfer");
    assert_eq!(
        evidence.fetched_blobs, 0,
        "nothing is fetched when all present"
    );
    assert_eq!(
        evidence.local_hit_blobs, 2,
        "both tracked blobs are local hits"
    );
}

// ---------------------------------------------------------------------------
// Continuation: reuse of the Session resume path (ProductionResumeMachinery).
// ---------------------------------------------------------------------------

/// A snapshot provider that branches into a fresh real temp directory so the
/// forker genuinely restores a workspace and regenerates the native session file.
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
            metadata: std::collections::HashMap::new(),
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
            meta: std::collections::HashMap::new(),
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

/// The mocked process-spawn boundary: records the launch config and returns a real
/// [`MockRunningAgent`] adopted under the same session id (the continuity guard).
#[derive(Default)]
struct RecordingLauncher {
    launched: Mutex<Vec<(String, AgentLaunchConfig)>>,
    produced: Mutex<Vec<Arc<MockRunningAgent>>>,
}

impl RecordingLauncher {
    fn last_produced(&self) -> Arc<MockRunningAgent> {
        self.produced.lock().unwrap().last().cloned().expect("a process was launched")
    }
}

#[async_trait]
impl ResumeLauncher for RecordingLauncher {
    async fn launch(
        &self,
        session_id: &str,
        launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent> {
        self.launched
            .lock()
            .unwrap()
            .push((session_id.to_string(), launch_config.clone()));
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        self.produced.lock().unwrap().push(agent.clone());
        Ok(agent as SharedRunningAgent)
    }
}

fn resume_machinery(root: PathBuf, launcher: Arc<RecordingLauncher>) -> ProductionResumeMachinery {
    let factory: ProviderFactory =
        Arc::new(move |_ws: &Path| Ok(Arc::new(TempWorkspaceProvider { root: root.clone() }) as _));
    let mut m = ProductionResumeMachinery::new(factory, launcher);
    m.register_writer(
        AgentType::MockAgent,
        Arc::new(MockAgentSessionWriter::new()),
    );
    m
}

/// M2 verification `e2e_switch_os_session_continues_on_target`:
///
/// After the working tree is materialized on the target, the session continues on
/// the target-OS executor through the Session resume path with continuous history
/// (the pre-dormant turns precede the injected continuation) and serves the next
/// turn — indistinguishable above the `Session` boundary from the original leader.
#[tokio::test]
async fn e2e_switch_os_session_continues_on_target() {
    use ah_running_agent::{AgentInput, Session, SessionDeliverer};

    let log = test_log("e2e-switch-os-session-continues-on-target");
    let _failure_log = FailureLog(log.clone());
    let tmp = tempfile::tempdir().expect("tempdir");

    // --- The target working tree is materialized first (the M2 pre-step). ------
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());
    // Fence files carry the base-commit tracked tree; the working modification is
    // carried by the delta layer (see the vcs-only test for the rationale).
    let lib = FencedFile::new("src/lib.rs", b"pub fn base() {}\n".to_vec());
    let readme = FencedFile::new("README.md", b"base readme\n".to_vec());
    let target_cas = Arc::new(DiskBlobStore::new(tmp.path().join("target-cas")).unwrap());
    let mut source_blobs = HashMap::new();
    source_blobs.insert(lib.blob_hash(), lib.content.clone());
    source_blobs.insert(readme.blob_hash(), readme.content.clone());
    let transport = Arc::new(InMemoryBlobTransport::new(source_blobs));
    let fence = FencedSnapshot {
        base_commit: base_commit.clone(),
        files: vec![lib, readme],
        delta,
    };
    let target_root = tmp.path().join("target");
    let source_for_clone = source_repo.clone();
    WorkingTreeMaterializer::new(target_cas, transport)
        .materialize(&fence, &target_root, move |commit, root| {
            clean_clone_from(&source_for_clone, commit, root)
        })
        .expect("materialize working tree on target before continuation");

    // --- Continue the session on the target via the resume path. ---------------
    let session_id = "sess-switch-os";
    let launcher = Arc::new(RecordingLauncher::default());
    let machinery = resume_machinery(tmp.path().join("fork"), launcher.clone());

    // The canonical pre-dormant history from before the OS boundary.
    let metadata = SessionMetadata::new(session_id.to_string(), target_root.clone());
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);
    timeline.push_event(ObservedEvent::new(
        "e1".into(),
        ObservedEventKind::UserMessage {
            content: "pre-migration user turn".into(),
        },
        0,
    ));
    timeline.push_event(ObservedEvent::new(
        "e2".into(),
        ObservedEventKind::AgentMessage {
            content: "pre-migration agent reply".into(),
            is_thinking: false,
        },
        0,
    ));

    let ctx = ResumeContext {
        session_id: session_id.to_string(),
        resume_generation: "switch-os-generation-1".to_string(),
        agent_type: AgentType::MockAgent,
        agent_name: None,
        workspace_path: target_root.clone(),
        workspace_provider: None,
        history: vec![],
        observed_timeline: Some(timeline),
        queued_messages: vec!["continue on the new OS".to_string()],
    };

    let resumed = machinery.resume(ctx).await.expect("resume on target");
    std::fs::write(
        &log,
        format!(
            "session_id={session_id}\nworkspace={}\nresume_generation=switch-os-generation-1\n",
            target_root.display()
        ),
    )
    .expect("write switch-OS resume evidence");

    // The new agent process becomes the session's live handle under the SAME id.
    assert_eq!(
        resumed.session_id(),
        session_id,
        "the resumed leader is adopted under the same session id (history continuity)"
    );
    assert!(resumed.is_running().await, "the target leader is live");

    // History continuity: the regenerated native session file holds the pre-dormant
    // turns, in order, and the queued continuation is the prompt the resumed
    // process is launched with (the turn it takes next), not also a turn in
    // the file.
    let (_lid, config) = launcher.launched.lock().unwrap()[0].clone();
    assert!(config.resume_mode, "resumed via the per-agent resume flag");
    let session_file =
        config.session_file_path.clone().expect("regenerated native session file path");
    let contents = std::fs::read_to_string(&session_file).expect("read regenerated session file");
    let user = contents.find("pre-migration user turn").expect("pre-dormant user turn present");
    let reply = contents
        .find("pre-migration agent reply")
        .expect("pre-dormant agent turn present");
    assert!(
        user < reply,
        "history is continuous across the OS boundary, got:\n{contents}"
    );
    assert!(
        !contents.contains("continue on the new OS"),
        "the continuation is the launch prompt, not a turn in the file:\n{contents}"
    );
    assert_eq!(
        config.launch_prompt().as_deref(),
        Some("continue on the new OS")
    );

    // The continued session serves the next turn on the target executor.
    let mut session = Session::live(session_id, resumed.clone());
    let outcome = session
        .deliver("the next turn on target", SessionDeliverer::Human)
        .await
        .expect("deliver the next turn");
    assert_eq!(
        outcome,
        ah_running_agent::SessionDeliveryOutcome::PushedToLive,
        "the migrated session is live and serves the next turn on the target"
    );
    let mock = launcher.last_produced();
    let inputs = mock.recorded_inputs().await;
    assert!(
        inputs
            .iter()
            .any(|i| matches!(i, AgentInput::Prompt(p) if p == "the next turn on target")),
        "the resumed target process serves the next turn, got: {inputs:?}"
    );
}

/// A tampered fetch must fail verification even through the full integration path
/// (defense-in-depth for the cross-OS transfer).
#[test]
fn switch_os_tampered_transfer_is_rejected() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (source_repo, base_commit, delta) = build_source_repo(tmp.path());
    // Fence files carry the base-commit tracked tree (the working modification is a
    // delta layer); the transport tampers with the lib.rs base blob.
    let lib = FencedFile::new("src/lib.rs", b"pub fn base() {}\n".to_vec());
    let readme = FencedFile::new("README.md", b"base readme\n".to_vec());

    let target_cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());
    // Neither blob is present locally, and the transport tampers with lib.rs.
    let mut source_blobs = HashMap::new();
    source_blobs.insert(lib.blob_hash(), b"TAMPERED CONTENT".to_vec());
    source_blobs.insert(readme.blob_hash(), readme.content.clone());
    let transport = Arc::new(InMemoryBlobTransport::new(source_blobs));

    let fence = FencedSnapshot {
        base_commit,
        files: vec![lib, readme],
        delta,
    };
    let err = WorkingTreeMaterializer::new(target_cas, transport)
        .materialize(&fence, &tmp.path().join("target"), move |commit, root| {
            clean_clone_from(&source_repo, commit, root)
        })
        .expect_err("tampered cross-OS transfer must be rejected");
    assert!(matches!(err, MaterializeError::HashMismatch { .. }));
}
