// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3b end to end: session subsets composed of the shared operations, per
//! provider (`specs/Workspace-Repositories.md` § "Preparing a session
//! subset", step 2; milestone
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`,
//! WA3b verification).
//!
//! The session-subset store composes `ah snapshot create`,
//! `ah branch create --from-snapshot`, `ah branch exec … finish-subset`,
//! `ah branch delete` and `ah snapshot delete` through its production
//! implementation (`ah_rest_server::subset_operations::AhSubsetOperations`)
//! and this checkout's `ah`. The WA3 scenarios
//! (`crates/ah-session-subset/tests/common/mod.rs`) run unchanged on each
//! provider: real Git repositories in the alternates layout, a build whose
//! outputs show whether it rebuilt, real parking.
//!
//! # Mocks
//!
//! None. ZFS, Btrfs and AgentHarborFS FUSE run on the repository's test
//! filesystems through this checkout's snapshots daemon (the machine-wide
//! one is refused), and a missing one fails the case: none skips. The
//! interpose cases start this checkout's `ah-fs-snapshots-daemon` as a
//! test-owned interpose supervisor (`common/interpose_branches.rs`). Every
//! `ah` gets a per-test profile (`common/user_profile.rs`), so its records
//! go nowhere else.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../../ah-session-subset/tests/common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;
#[path = "common/interpose_branches.rs"]
mod interpose_branches;
#[path = "common/user_profile.rs"]
mod user_profile;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_process_output::ReliableOutput as _;
use ah_rest_server::subset_operations::AhSubsetOperations;
// Only the Linux crash-reclaim test reads instance phases.
#[cfg(target_os = "linux")]
use ah_session_subset::InstancePhase;
use ah_session_subset::{ExecutorPlacement, PreparationPath, SessionSubsetStore, SubsetOperations};
use common::*;

const TENANT: &str = "org-wa3b";

/// One case's `ah`: a private profile, the snapshots daemon `ah` reaches,
/// and (for interpose) the test-owned supervisor and the shim.
struct Env {
    profile: tempfile::TempDir,
    daemon_socket: Option<PathBuf>,
    interpose: Option<interpose_branches::SnapshotsDaemon>,
    /// Extra variables (a debug-build seam).
    extra: Vec<(&'static str, String)>,
}

impl Env {
    /// The repository's test snapshots daemon (ZFS, Btrfs, FUSE).
    #[cfg(target_os = "linux")]
    fn test_daemon() -> Self {
        let socket = host_zfs_isolation::isolated_snapshots_socket();
        Self {
            profile: tempfile::TempDir::new().unwrap(),
            daemon_socket: Some(PathBuf::from(socket)),
            interpose: None,
            extra: Vec::new(),
        }
    }

    /// A test-owned interpose supervisor.
    fn interpose(tag: &str) -> Self {
        let daemon = interpose_branches::SnapshotsDaemon::start(tag);
        Self {
            profile: tempfile::TempDir::new().unwrap(),
            daemon_socket: Some(daemon.socket().to_path_buf()),
            interpose: Some(daemon),
            extra: Vec::new(),
        }
    }

    fn vars(&self) -> Vec<(String, PathBuf)> {
        let mut vars: Vec<(String, PathBuf)> = user_profile::user_profile_env(self.profile.path())
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        if let Some(socket) = &self.daemon_socket {
            vars.push(("AH_FS_SNAPSHOTS_DAEMON_SOCKET".into(), socket.clone()));
        }
        if let Some(daemon) = &self.interpose {
            let (key, shim) = interpose_branches::shim_env();
            vars.push((key.into(), shim));
            let (key, hint) = daemon.runtime_hint_env();
            vars.push((key.into(), hint));
        }
        for (key, value) in &self.extra {
            vars.push(((*key).into(), PathBuf::from(value)));
        }
        vars
    }

    /// The production operations through this checkout's `ah`.
    fn ops(&self, fs_snapshots: Option<&str>) -> AhSubsetOperations {
        let mut ops = AhSubsetOperations::new(env!("CARGO_BIN_EXE_ah"))
            .with_fs_snapshots(fs_snapshots.map(str::to_string));
        for key in interpose_branches::CLEARED_ENV {
            ops = ops.without_env(*key);
        }
        for (key, value) in self.vars() {
            ops = ops.with_env(key, value);
        }
        ops
    }

    /// `ah` with this case's environment.
    fn ah(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        for key in interpose_branches::CLEARED_ENV {
            cmd.env_remove(key);
        }
        cmd.envs(self.vars());
        cmd
    }

    /// The live branches `ah branch list --json` reports.
    fn branch_ids(&self) -> Vec<String> {
        let out = self.ah().args(["branch", "list", "--json"]).reliable_output().unwrap();
        assert!(
            out.status.success(),
            "branch list: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        value["branches"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["branch_id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `ah branch exec <branch> -- sh -c <script>`: its stdout, failing the
    /// test on a non-zero exit.
    fn exec(&self, branch: &str, script: &str) -> String {
        let out = self
            .ah()
            .args(["branch", "exec", branch, "--", "sh", "-c", script])
            .reliable_output()
            .unwrap();
        assert!(
            out.status.success(),
            "branch exec {branch} -- {script}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

/// A store over `ops` with its state in `base`.
fn store(base: &Path, ops: AhSubsetOperations) -> SessionSubsetStore {
    SessionSubsetStore::new(
        base.join("state"),
        Some(Arc::new(ops) as Arc<dyn SubsetOperations>),
    )
    .unwrap()
}

/// `e2e_wa3_two_subsets_from_one_baseline` through the composed operations
/// on a baseline created under `fixture_root`: both instances are clones by
/// `provider`, each instance's branch is listed while it lives and gone
/// after `end_session` plus `cleanup`, the baseline is unchanged, the
/// parking time is recorded, and the baseline's snapshot is released.
///
/// Linux and macOS: the copy-on-write providers it drives have Linux cells
/// (ZFS, Btrfs, AgentHarborFS over FUSE) and one macOS cell (AgentHarborFS
/// over FSKit).
fn two_subsets_through_ah(
    env: &Env,
    fixture_root: &Path,
    fs_snapshots: &str,
    provider: &str,
    prepare_root: impl FnOnce(&Path),
) {
    let mut log = TestLog::new(&format!(
        "e2e_wa3b_two_subsets_on_{provider}_{fs_snapshots}"
    ));
    let base = tempfile::Builder::new()
        .prefix("wa3b-subsets-")
        .tempdir_in(fixture_root)
        .unwrap();
    // The baseline root (`Workspace::create` puts it at `<base>/workspace`),
    // made by the provider's own means where it needs them.
    prepare_root(&base.path().join("workspace"));
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib", "tools"],
        Layout::Alternates,
    );
    let state = tempfile::TempDir::new().unwrap();
    let store = store(state.path(), env.ops(Some(fs_snapshots)));
    let baseline_id = format!("b{}", std::process::id());
    let baseline = store.publish_baseline(&baseline_id, &ws.descriptor(TENANT), &ws.root).unwrap();
    log.line(format!("{baseline:?}"));
    assert_eq!(
        baseline.provider.as_deref(),
        Some(provider),
        "captured by the shared selection's provider: {baseline:?}"
    );
    two_subsets(&store, &baseline_id, &ws, &ws.root, &mut log);
    let records = store.instances().unwrap();
    assert_eq!(records.len(), 2, "{records:?}");
    let live = env.branch_ids();
    for record in &records {
        assert_eq!(
            record.preparation_path,
            PreparationPath::Clone {
                provider: provider.to_string()
            }
        );
        assert!(record.parking_ms.is_some(), "the parking time is recorded");
        let id = record.branch_id.as_deref().expect("a branch id");
        assert!(live.iter().any(|b| b == id), "{id} is listed: {live:?}");
    }
    for record in &records {
        store.end_session(&record.id).unwrap();
    }
    let report = store.cleanup(std::slice::from_ref(&baseline_id)).unwrap();
    assert_eq!(report.removed_instances.len(), 2, "{report:?}");
    assert_eq!(report.removed_baselines, vec![baseline_id.clone()]);
    let live = env.branch_ids();
    for record in &records {
        let id = record.branch_id.as_deref().unwrap();
        assert!(!live.iter().any(|b| b == id), "{id} is gone: {live:?}");
    }
    let snapshots = env.ah().args(["snapshot", "list", "--json"]).reliable_output().unwrap();
    let snapshots = String::from_utf8_lossy(&snapshots.stdout);
    assert!(
        !snapshots.contains(baseline.snapshot.as_deref().unwrap()),
        "the baseline's snapshot is released: {snapshots}"
    );
}

/// `store.prepare(request)`, or a panic carrying the whole error, which is
/// first written to the case's own log: a later step of a test session can
/// replace the JUnit report the runner keeps, and the log file stays.
fn prepared(
    store: &SessionSubsetStore,
    request: &ah_session_subset::SessionSubsetRequest<'_>,
    log: &mut TestLog,
) -> ah_session_subset::PublishedSessionSubset {
    match store.prepare(request) {
        Ok(view) => view,
        Err(error) => {
            let message = format!("prepare {} failed: {error}", request.session_id);
            log.line(&message);
            panic!("{message} (test log: {})", log.path.display());
        }
    }
}

/// `e2e_wa3b_two_subsets_on_agentharborfs_interpose_*`: two instances of
/// one baseline under interpose. The host sees only the baseline (an
/// interpose branch is visible to processes bound to it), so each instance
/// is checked through a bound `ah branch exec`: it sees its own parking and
/// warm outputs; the other instance, the baseline seen by a plain process,
/// and the host do not.
fn two_interpose_subsets(env: &Env, fs_snapshots: &str) {
    let mut log = TestLog::new(&format!("e2e_wa3b_two_subsets_interpose_{fs_snapshots}"));
    let base = tempfile::Builder::new().prefix("wa3b-ip-").tempdir().unwrap();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib", "tools"],
        Layout::Alternates,
    );
    let state = tempfile::TempDir::new().unwrap();
    let store = store(state.path(), env.ops(Some(fs_snapshots)));
    let baseline = store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    log.line(format!("{baseline:?}"));
    assert_eq!(
        baseline.provider.as_deref(),
        Some("agentharborfs"),
        "{baseline:?}"
    );
    let before = tree_checksum(&ws.root);
    let first = prepared(
        &store,
        &request("s1", "b1", &["app", "lib"], ExecutorPlacement::Developer),
        &mut log,
    );
    let second = prepared(
        &store,
        &request("s2", "b1", &["tools"], ExecutorPlacement::Developer),
        &mut log,
    );
    for view in [&first, &second] {
        assert_eq!(
            *view.preparation_path(),
            PreparationPath::Clone {
                provider: "agentharborfs".into()
            }
        );
        assert!(
            view.record().interpose_endpoint.is_some(),
            "an interpose binding: {:?}",
            view.record()
        );
    }
    let probe = "for p in app lib tools .ah-parked/app .ah-parked/lib .ah-parked/tools; do \
                 if [ -e \"$p\" ]; then echo \"has:$p\"; fi; done; \
                 cat app/target/out.txt tools/target/out.txt 2>/dev/null | wc -l";
    let one = env.exec(
        first.branch_id().unwrap(),
        &format!("cd \"$AH_BRANCH_PATH\" && {probe}"),
    );
    log.line(format!("first: {one}"));
    for line in ["has:app", "has:lib", "has:.ah-parked/tools"] {
        assert!(one.lines().any(|l| l == line), "{line}: {one}");
    }
    assert!(
        !one.contains("has:tools\n") && !one.contains("has:.ah-parked/lib"),
        "{one}"
    );
    let two = env.exec(
        second.branch_id().unwrap(),
        &format!("cd \"$AH_BRANCH_PATH\" && {probe}"),
    );
    log.line(format!("second: {two}"));
    for line in ["has:tools", "has:.ah-parked/app", "has:.ah-parked/lib"] {
        assert!(two.lines().any(|l| l == line), "{line}: {two}");
    }
    assert!(!two.lines().any(|l| l == "has:app"), "{two}");
    // The host (a plain process) sees the baseline, unchanged and unparked.
    assert!(ws.root.join("lib").is_dir() && !ws.root.join(".ah-parked").exists());
    assert_eq!(tree_checksum(&ws.root), before, "the baseline is unchanged");

    let live = env.branch_ids();
    for view in [&first, &second] {
        assert!(
            live.iter().any(|b| b == view.branch_id().unwrap()),
            "{live:?}"
        );
        store.end_session(&view.record().id).unwrap();
    }
    let report = store.cleanup(&["b1".to_string()]).unwrap();
    assert_eq!(report.removed_instances.len(), 2, "{report:?}");
    let live = env.branch_ids();
    for view in [&first, &second] {
        assert!(
            !live.iter().any(|b| b == view.branch_id().unwrap()),
            "{live:?}"
        );
    }
}

/// Linux interpose: `fs-snapshots = agentharborfs-interpose`.
#[cfg(target_os = "linux")]
#[test]
fn e2e_wa3b_two_subsets_on_agentharborfs_interpose_linux() {
    let env = Env::interpose("subsets-ip");
    two_interpose_subsets(&env, "agentharborfs-interpose");
}

/// macOS where FSKit is unavailable: once with `auto` (which resolves to
/// interpose) and once with the provider named. FSKit is reported
/// unavailable through the debug-build seam the F1 cells use, never by
/// changing the host.
#[cfg(target_os = "macos")]
#[test]
fn e2e_wa3b_two_subsets_on_agentharborfs_interpose_macos_without_fskit() {
    for fs_snapshots in ["auto", "agentharborfs-interpose"] {
        let mut env = Env::interpose("subsets-ip-mac");
        env.extra.push(("AGENTHARBORFS_TEST_FSKIT_UNAVAILABLE", "1".into()));
        two_interpose_subsets(&env, fs_snapshots);
    }
}

/// Linux ZFS (the test dataset, this checkout's snapshots daemon).
#[cfg(target_os = "linux")]
#[test]
fn e2e_wa3b_two_subsets_on_zfs_linux() {
    let env = Env::test_daemon();
    let host = host_zfs_isolation::HostBranchSnapshots::capture();
    let root = host_zfs_isolation::zfs_fixture_root();
    two_subsets_through_ah(&env, &root, "zfs", "zfs", |_| {});
    host.assert_none_new("e2e_wa3b_two_subsets_on_zfs_linux");
}

/// Linux Btrfs (the loop-device test filesystem).
#[cfg(target_os = "linux")]
#[test]
fn e2e_wa3b_two_subsets_on_btrfs_linux() {
    let env = Env::test_daemon();
    let mount = ah_cli::test_config::get_btrfs_test_mount_point().unwrap_or_else(|error| {
        panic!("the Btrfs test filesystem is not available ({error:#}); run `just create-test-filesystems`")
    });
    // The Btrfs provider snapshots a subvolume, so the baseline root is one.
    let mut root = None;
    two_subsets_through_ah(&env, &mount, "btrfs", "btrfs", |path| {
        let made = Command::new("btrfs")
            .args(["subvolume", "create"])
            .arg(path)
            .reliable_output()
            .expect("btrfs subvolume create");
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        root = Some(path.to_path_buf());
    });
    if let Some(root) = root {
        let _ = Command::new("btrfs").args(["subvolume", "delete"]).arg(root).status();
    }
}

/// Linux AgentHarborFS FUSE.
#[cfg(target_os = "linux")]
#[test]
fn e2e_wa3b_two_subsets_on_agentharborfs_fuse_linux() {
    let env = Env::test_daemon();
    let root = ah_cli::test_config::get_preferred_test_filesystem_root()
        .unwrap_or_else(std::env::temp_dir);
    two_subsets_through_ah(&env, &root, "agentharborfs-fuse", "agentharborfs", |_| {});
}

/// A root no copy-on-write provider serves (the deployment selects Git)
/// records the baseline without a snapshot, with the probed providers'
/// notes; its sessions take the fallback with that reason, and nothing fails
/// with "is not on a mounted ZFS dataset". A baseline whose snapshot is
/// gone also takes the fallback.
#[cfg(target_os = "linux")]
#[test]
fn wa3b_a_root_no_cow_provider_serves_takes_the_fallback() {
    let mut log = TestLog::new("wa3b_a_root_no_cow_provider_serves_takes_the_fallback");
    let env = Env::interpose("fallback");
    let base = tempfile::Builder::new().prefix("wa3b-fb-").tempdir().unwrap();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let materializer = CloneMaterializer(ws.upstreams.clone());

    let state = tempfile::TempDir::new().unwrap();
    let git_only = store(state.path(), env.ops(Some("git")));
    let baseline = git_only.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    log.line(format!("{baseline:?}"));
    assert!(
        baseline.snapshot.is_none() && baseline.provider.is_none(),
        "{baseline:?}"
    );
    let reason = baseline.fallback_reason.clone().expect("a reason");
    assert!(reason.contains("probed providers"), "{reason}");
    let mut req = request("s1", "b1", &["app"], ExecutorPlacement::Developer);
    req.fallback = Some(&materializer);
    let view = git_only.prepare(&req).unwrap();
    match view.preparation_path() {
        PreparationPath::Fallback { reason: taken } => assert_eq!(*taken, reason),
        other => panic!("expected the fallback, got {other:?}"),
    }
    assert!(
        !reason.contains("is not on a mounted ZFS dataset"),
        "{reason}"
    );
    assert!(!view.session_root().join("lib").exists());

    // A baseline whose snapshot is gone.
    let state = tempfile::TempDir::new().unwrap();
    let ops = env.ops(Some("agentharborfs-interpose"));
    let interpose = store(state.path(), ops.clone());
    let baseline = interpose.publish_baseline("b2", &ws.descriptor(TENANT), &ws.root).unwrap();
    let snapshot = baseline.snapshot.clone().expect("captured");
    ops.delete_snapshot(&snapshot).unwrap();
    let mut req = request("s2", "b2", &["app"], ExecutorPlacement::Developer);
    req.fallback = Some(&materializer);
    let view = interpose.prepare(&req).unwrap();
    match view.preparation_path() {
        PreparationPath::Fallback { reason } => {
            assert!(reason.contains("no longer held"), "{reason}")
        }
        other => panic!("expected the fallback, got {other:?}"),
    }
}

/// The negative control: on the ZFS test dataset the same steps take the
/// clone path with provider `zfs`.
#[cfg(target_os = "linux")]
#[test]
fn wa3b_a_root_no_cow_provider_serves_takes_the_fallback_zfs_control() {
    let env = Env::test_daemon();
    let base = tempfile::Builder::new()
        .prefix("wa3b-fbz-")
        .tempdir_in(host_zfs_isolation::zfs_fixture_root())
        .unwrap();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let state = tempfile::TempDir::new().unwrap();
    let store = store(state.path(), env.ops(None));
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    let view = store
        .prepare(&request("s1", "b1", &["app"], ExecutorPlacement::Developer))
        .unwrap();
    assert_eq!(
        *view.preparation_path(),
        PreparationPath::Clone {
            provider: "zfs".into()
        }
    );
    store.end_session(&view.record().id).unwrap();
    store.cleanup(&["b1".to_string()]).unwrap();
}

/// The environment variable the crash helper reads its job from.
const CRASH_HELPER_ENV: &str = "WA3B_SUBSET_CRASH_JOB";

/// Run by `e2e_wa3b_a_crash_after_branch_creation_is_reclaimed` in a child
/// process: one preparation, which dies at the `cloned` abort point (after
/// `ah branch create` returned). Without the job it does nothing.
#[test]
fn wa3b_subset_crash_helper() {
    let Ok(job) = std::env::var(CRASH_HELPER_ENV) else {
        return;
    };
    let job: serde_json::Value = serde_json::from_str(&job).unwrap();
    let env = Env {
        profile: tempfile::TempDir::new().unwrap(),
        daemon_socket: None,
        interpose: None,
        extra: Vec::new(),
    };
    let mut ops = AhSubsetOperations::new(env!("CARGO_BIN_EXE_ah"))
        .with_fs_snapshots(Some("agentharborfs-interpose".into()));
    for key in interpose_branches::CLEARED_ENV {
        ops = ops.without_env(*key);
    }
    for (key, value) in job["env"].as_object().unwrap() {
        ops = ops.with_env(key, value.as_str().unwrap());
    }
    drop(env);
    let store = SessionSubsetStore::new(
        job["state"].as_str().unwrap(),
        Some(Arc::new(ops) as Arc<dyn SubsetOperations>),
    )
    .unwrap();
    let _ = store.prepare(&request(
        "crash",
        "b1",
        &["app"],
        ExecutorPlacement::Developer,
    ));
}

/// With the abort point `cloned`, preparation stops after `ah branch
/// create` returned. The next `cleanup` deletes that branch through
/// `ah branch delete`, and `ah branch list` no longer shows it. The
/// negative control: a published instance at the same point is kept.
#[cfg(target_os = "linux")]
#[test]
fn e2e_wa3b_a_crash_after_branch_creation_is_reclaimed() {
    use std::os::unix::process::ExitStatusExt as _;
    let mut log = TestLog::new("e2e_wa3b_a_crash_after_branch_creation_is_reclaimed");
    let env = Env::interpose("crash");
    let base = tempfile::Builder::new().prefix("wa3b-crash-").tempdir().unwrap();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let state = tempfile::TempDir::new().unwrap();
    let store = store(state.path(), env.ops(Some("agentharborfs-interpose")));
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    let kept = store
        .prepare(&request(
            "kept",
            "b1",
            &["app"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();

    let vars: serde_json::Map<String, serde_json::Value> = env
        .vars()
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                serde_json::Value::String(v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let job = serde_json::json!({
        "state": state.path().join("state"),
        "env": vars,
    });
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "wa3b_subset_crash_helper", "--nocapture"])
        .env(CRASH_HELPER_ENV, job.to_string())
        .env(ah_session_subset::abort_points::ABORT_AT_ENV, "cloned")
        .status()
        .unwrap();
    log.line(format!("{status:?}"));
    assert_eq!(
        status.signal(),
        Some(6),
        "the helper dies at the abort point"
    );
    let crashed: Vec<_> = store
        .instances()
        .unwrap()
        .into_iter()
        .filter(|r| r.phase == InstancePhase::Preparing)
        .collect();
    assert_eq!(crashed.len(), 1, "{crashed:?}");
    let branch = crashed[0].branch_id.clone().expect("the branch was created");
    assert!(
        env.branch_ids().contains(&branch),
        "the crashed branch exists"
    );

    let report = store.cleanup(&[]).unwrap();
    assert_eq!(report.removed_instances, vec![crashed[0].id.clone()]);
    let live = env.branch_ids();
    assert!(!live.contains(&branch), "{branch} is deleted: {live:?}");
    assert!(
        live.iter().any(|b| Some(b.as_str()) == kept.branch_id()),
        "the published instance is kept: {live:?}"
    );
    store.end_session(&kept.record().id).unwrap();
    store.cleanup(&["b1".to_string()]).unwrap();
}

/// The fallback materializer: `git clone` of each selected repository's
/// upstream at its commit.
/// Linux only, as the fallback tests that use it.
#[cfg(target_os = "linux")]
struct CloneMaterializer(std::collections::BTreeMap<String, PathBuf>);

#[cfg(target_os = "linux")]
impl ah_session_subset::ClosureMaterializer for CloneMaterializer {
    fn materialize(
        &self,
        repositories: &[ah_session_subset::SubsetRepository],
        destination: &Path,
    ) -> Result<(), String> {
        for repo in repositories {
            let upstream = self.0.get(&repo.id).ok_or("no upstream")?;
            let target = destination.join(&repo.path);
            git(
                destination,
                &["clone", "-q", &path_str(upstream), &path_str(&target)],
            );
            git(&target, &["checkout", "-q", &repo.commit]);
        }
        Ok(())
    }
}

/// The AgentHarborFS kernel-transport mount an instance lives in, and its
/// branch directory: `<mount>/branches/<id>/<rel>` gives `<mount>` and
/// `<mount>/branches/<id>`.
#[cfg(target_os = "linux")]
fn fuse_mount_of(root: &Path) -> (PathBuf, PathBuf) {
    let components: Vec<_> = root.components().collect();
    let index = components
        .iter()
        .rposition(|c| matches!(c, std::path::Component::Normal(n) if *n == "branches"))
        .unwrap_or_else(|| {
            panic!(
                "the instance {} is not a branch directory of an AgentHarborFS mount",
                root.display()
            )
        });
    let mount: PathBuf = components[..index].iter().collect();
    let branch: PathBuf = components[..index + 2].iter().collect();
    (mount, branch)
}

/// Linux, FUSE, `enforced` placement, through `launch_first_command`: the
/// session reads and writes its own root, and cannot list or open another
/// branch (a sibling instance's), `snapshots/`, the mount's
/// `.agentharborfs/` or its own branch's `.agentharborfs/control` (F2,
/// `specs/Workspace-Repositories.md` § "What a narrowed selection
/// guarantees"). The negative control: under `focus` placement only the
/// parking directory is hidden, so the same session reaches `branches/`.
#[cfg(target_os = "linux")]
#[test]
fn e2e_wa3b_hosted_agentharborfs_subset_reaches_no_other_copy() {
    let mut log = TestLog::new("e2e_wa3b_hosted_agentharborfs_subset_reaches_no_other_copy");
    require_sandbox(&mut log);
    let env = Env::test_daemon();
    let fixtures = ah_cli::test_config::get_preferred_test_filesystem_root()
        .unwrap_or_else(std::env::temp_dir);
    let base = tempfile::Builder::new().prefix("wa3b-hosted-").tempdir_in(fixtures).unwrap();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let state = tempfile::TempDir::new().unwrap();
    let store = store(state.path(), env.ops(Some("agentharborfs-fuse")));
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    let hosted = store
        .prepare(&request(
            "hosted",
            "b1",
            &["app"],
            ExecutorPlacement::Hosted,
        ))
        .unwrap();
    let sibling = store
        .prepare(&request(
            "sibling",
            "b1",
            &["lib"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();
    let focus = store
        .prepare(&request(
            "focus",
            "b1",
            &["app"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();
    assert_eq!(
        *hosted.preparation_path(),
        PreparationPath::Clone {
            provider: "agentharborfs".into()
        }
    );
    let root = hosted.session_root().to_path_buf();
    let (mount, own_branch) = fuse_mount_of(&root);
    let sibling_root = sibling.session_root().display().to_string();
    log.line(format!(
        "mount {} own {} sibling {sibling_root}",
        mount.display(),
        own_branch.display()
    ));
    let probes = |root: &Path| {
        format!(
            r#"{PROBE_HELPERS}
echo own > {root}/app/own.txt && probe own_write {root}/app/own.txt
probe own_read {root}/app/src.txt
probe_dir branches {mount}/branches
probe sibling {sibling_root}/lib/src.txt
probe_dir sibling_dir {sibling_root}
probe_dir snapshots {mount}/snapshots
probe_dir control_plane {mount}/.agentharborfs
probe own_control {own}/.agentharborfs/control
probe_dir parked {root}/.ah-parked
"#,
            root = root.display(),
            mount = mount.display(),
            own = own_branch.display(),
        )
    };
    let out = run_in_view(&hosted, &probes(&root));
    log.line(&out);
    for name in ["own_write", "own_read"] {
        assert!(readable(&out, name), "{name} is reachable: {out}");
    }
    for name in [
        "branches",
        "sibling",
        "sibling_dir",
        "snapshots",
        "control_plane",
        "own_control",
        "parked",
    ] {
        assert!(
            denied(&out, name),
            "{name} is hidden from the hosted session: {out}"
        );
    }

    // Negative control: focus placement hides only the parking directory.
    let focus_root = focus.session_root().to_path_buf();
    let out = run_in_view(&focus, &probes(&focus_root));
    log.line(&out);
    assert!(denied(&out, "parked"), "{out}");
    assert!(
        readable(&out, "branches"),
        "focus placement does not hide branches/: {out}"
    );

    for view in [&hosted, &sibling, &focus] {
        store.end_session(&view.record().id).unwrap();
    }
    store.cleanup(&["b1".to_string()]).unwrap();
}

#[cfg(target_os = "linux")]
fn readable(stdout: &str, name: &str) -> bool {
    stdout.lines().any(|line| line.starts_with(&format!("READABLE:{name}:")))
}

#[cfg(target_os = "linux")]
fn denied(stdout: &str, name: &str) -> bool {
    stdout.lines().any(|line| line == format!("DENIED:{name}"))
}

/// macOS AgentHarborFS FSKit: the same scenario through the FSKit transport
/// (FSKit is enabled on the macOS hosts; no seam is set). The instances are
/// clones by `agentharborfs`, and each instance's `branch_path` is a branch
/// directory of the FSKit mount.
#[cfg(target_os = "macos")]
#[test]
fn e2e_wa3b_two_subsets_on_agentharborfs_fskit_macos() {
    let env = Env {
        profile: tempfile::TempDir::new().unwrap(),
        daemon_socket: None,
        interpose: None,
        extra: Vec::new(),
    };
    let fixtures = tempfile::Builder::new().prefix("wa3b-fskit-").tempdir().unwrap();
    two_subsets_through_ah(
        &env,
        fixtures.path(),
        "agentharborfs-fskit",
        "agentharborfs",
        |_| {},
    );
}
