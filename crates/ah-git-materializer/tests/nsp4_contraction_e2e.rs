// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP4 end-to-end: contracting a named starting point's caches with its
//! repositories (`specs/Named-Starting-Points.md` § "A contracted session
//! (NSP4)"; campaign `milestones/2026-11-13-Named-Starting-Points.milestones.org`,
//! NSP4 verification).
//!
//! Everything is real: a three-repository Git workspace with local bare
//! `file://` remotes, this crate's plain Git materializer driven through the
//! production preparer, the shipped cache backends over stores on disk,
//! WA3's baselines captured as ZFS snapshots through this checkout's
//! snapshots daemon on the ZFS test dataset (`specs/Test-Filesystem.md`
//! § "Real-ZFS tests stay on the test dataset"), session subsets cloned from
//! them, every probe run inside the Linux session sandbox with the view's
//! hidden paths, contracts sealed by `ah_execution_profiles::admission::seal`
//! and stored in a real (in-memory SQLite) database, and images written as
//! OCI layouts by the local image adapter. Every test fails, naming the
//! remedy, when the ZFS test dataset or the daemon is missing; none skips.
//!
//! **The oracle is content** (the campaign's "Test practice"): each
//! repository's `src.txt` holds a unique lowercase marker and its build
//! writes the uppercase form to `target/out.txt`, so a source byte and a
//! build-output byte of each repository can be told apart. The excluded
//! repository's markers are searched for (`grep -r`) in every directory the
//! session could read: its own root (with its cache store), the
//! preparation state (backend stores, artifact records, baselines,
//! instances), the baseline's snapshot directory, the rest of its own ZFS
//! clone and the materializer's cache and state, plus direct-path, symlink,
//! `/proc/self/root` and Git-alternates probes. The same scan of a full view
//! is the vacuity guard. The fixture's bare remotes stand for the hosting
//! service, outside the executor, and are not scanned.
//!
//! # Mocks
//!
//! None. No hook replaces production code: the falsifying mutations of the
//! verification entries are applied to the source by hand and reverted
//! (recorded in the campaign file).
//!
//! The session sandbox and the ZFS daemon are Linux-only, so the file is too.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_cache_algebra::CacheBackend as _;
use ah_cache_algebra::protocol::{CacheMode, ExportParams, Member, ProduceParams};
use ah_cache_algebra::reference::Store;
use ah_domain_types::sandbox::SandboxKind;
use ah_execution_profiles::admission::{SealInputs, policy_revision, seal, verify_stored};
use ah_execution_profiles::contract::{LaunchSettings, resolve_contract};
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_named_starting_points::prepare::{
    TRACKED_REFERENCE, produce_inputs, shipped_backend, shipped_backend_at,
};
use ah_named_starting_points::{
    CachePath, GitLsRemote, PreparationOutcome, PreparationRequest, PreparationState,
    PreparedSession, Preparer, Publication, SESSION_CACHE_DIR, SessionStart,
    StartingPointDefinition, UpdaterKey, WhenBusy, parse_definition, plan_contraction,
};
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use ah_rest_api_contract::ContractContraction;
use ah_rest_server::subset_operations::AhSubsetOperations;
use ah_session_subset::{
    ExecutorPlacement, PublishedSessionSubset, SelectionIsolation, SubsetOperations,
};
use ah_starting_point::local_image_adapter::{OciLayerSource, OciLayoutImageBuilder};
use serde_json::json;

const MEMBERSHIP: &str = ".agents/projects.toml";
const WORKSPACE: &str = "ws_01JC0000000000000000000000";
const ENVIRONMENT: &str = "linux-local";
const MEMBERS: [&str; 3] = ["alpha", "beta", "gamma"];
const EXCLUDED: &str = "gamma";

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

/// A per-test log under the target directory, named on failure only.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("nsp4");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(std::io::stderr(), "test log: {}", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Real ZFS through this checkout's snapshots daemon
// ---------------------------------------------------------------------------

fn zfs_test_dataset() -> String {
    std::env::var("AH_ZFS_TEST_DATASET")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "zfs_root/AH_test_zfs/test_dataset".to_string())
}

/// The test dataset's mount point and a client of this checkout's daemon
/// serving it. Fails — never skips — naming the remedy.
fn zfs_test_environment(log: &mut TestLog) -> (PathBuf, DaemonClient) {
    let socket = ah_domain_types::test_harness::isolated_snapshots_socket()
        .unwrap_or_else(|reason| panic!("{reason}"));
    let dataset = zfs_test_dataset();
    let output = std::process::Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint,mounted", &dataset])
        .reliable_output()
        .expect("run `zfs get`");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut lines = text.lines();
    let (Some(mountpoint), Some("yes")) = (lines.next(), lines.next()) else {
        panic!(
            "the ZFS test dataset {dataset} is not mounted ({}): run `just \
             create-test-filesystems`",
            text.trim()
        );
    };
    let mountpoint = PathBuf::from(mountpoint);
    let client = DaemonClient::with_socket_path(&socket);
    if let Err(error) = client.validate_zfs_owned_protocol(&dataset) {
        panic!(
            "the snapshots daemon at {} does not serve the ZFS test dataset {dataset}: {error}; \
             run `just start-ah-fs-snapshots-daemon`",
            socket.display()
        );
    }
    log.line(format!(
        "ZFS test dataset {dataset} at {}, daemon {}",
        mountpoint.display(),
        socket.display()
    ));
    (mountpoint, client)
}

/// The production session-subset operations (WA3b): this checkout's `ah`,
/// which reaches the test snapshots daemon the test runner selected
/// (`ah snapshot create`, `ah branch create --from-snapshot`, `ah branch
/// exec`, `ah branch delete`, `ah snapshot delete`).
fn subset_operations() -> Arc<dyn SubsetOperations> {
    Arc::new(AhSubsetOperations::new(
        ah_test_paths::require_workspace_binary("ah"),
    ))
}

/// The ZFS objects `views` owns through `ah`: each instance branch's clone
/// (`…-ah_branch_<id>`) and each baseline's snapshot (`<dataset>@<name>`).
fn zfs_objects_of(views: &ah_session_subset::SessionSubsetStore) -> Vec<String> {
    let mut objects: Vec<String> = views
        .instances()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|record| record.branch_id.map(|id| format!("ah_branch_{id}")))
        .collect();
    objects.extend(
        views
            .baselines()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|b| b.snapshot_native),
    );
    objects
}

fn zfs_names_containing(needle: &str) -> Vec<String> {
    let output = std::process::Command::new("zfs")
        .args(["list", "-H", "-t", "filesystem,snapshot", "-o", "name"])
        .reliable_output()
        .expect("run `zfs list`");
    assert!(output.status.success(), "`zfs list` failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| name.contains(needle))
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// The workspace
// ---------------------------------------------------------------------------

/// Each repository's build: writes the uppercase form of `src.txt` (its
/// output marker) to `target/out.txt` only when it is missing or older than
/// its source, and logs each real build to `$NSP4_BUILD_LOG`.
const BUILD_SH: &str = r#"#!/bin/sh
set -e
if [ -f target/out.txt ] && [ target/out.txt -nt src.txt ]; then
  echo "up-to-date $(basename "$PWD")"
else
  mkdir -p target
  tr 'a-z' 'A-Z' < src.txt > target/out.txt
  echo "$(basename "$PWD") $PWD" >> "$NSP4_BUILD_LOG"
fi
"#;

/// The per-repository recipe of a composable workspace.
const RECIPE_PER_REPOSITORY: &str = "for d in */; do (cd \"$d\" && sh build.sh); done";

/// The whole-workspace recipe: also a workspace-level output that mixes
/// every repository's output, which only a whole-workspace build can make.
const RECIPE_WHOLE_WORKSPACE: &str =
    "for d in */; do (cd \"$d\" && sh build.sh); done; cat */target/out.txt > combined.txt";

struct Ws {
    fixture: WorkspaceFixture,
    /// The ZFS test dataset's mount point.
    mountpoint: PathBuf,
    /// On the ZFS test dataset: the preparation state and the images.
    zfs: tempfile::TempDir,
    /// Outside ZFS: the materializer preparer's cache and state, the build
    /// log, fresh stores.
    work: tempfile::TempDir,
    dirs: PreparerDirs,
    tenant: String,
    /// A token unique to this run, part of every marker.
    token: String,
}

impl Ws {
    fn state_dir(&self) -> PathBuf {
        self.zfs.path().join("state")
    }

    fn build_log(&self) -> PathBuf {
        self.work.path().join("builds.log")
    }

    fn source(&self) -> SourceSpec {
        SourceSpec {
            repository: self.fixture.root.display().to_string(),
            revision: "HEAD".to_string(),
        }
    }

    /// `repo`'s source marker (in `src.txt`).
    fn source_marker(&self, repo: &str) -> String {
        format!("nsp4-src-{repo}-{}", self.token)
    }

    /// `repo`'s build-output marker (in `target/out.txt` and every cache
    /// derived from it).
    fn output_marker(&self, repo: &str) -> String {
        self.source_marker(repo).to_uppercase()
    }

    /// Both markers of `repo`.
    fn markers(&self, repo: &str) -> [String; 2] {
        [self.source_marker(repo), self.output_marker(repo)]
    }

    fn head(&self, member: &str) -> String {
        let path = self.fixture.member(member).expect("member");
        self.fixture.git(&path, &["rev-parse", "HEAD"]).expect("rev-parse")
    }
}

/// The three independent repositories of project `trio`, each holding
/// `build.sh` and its source marker.
fn workspace(log: &mut TestLog) -> Ws {
    workspace_with_dependencies(log, &[])
}

/// [`workspace`], with each `(repository, dependency)` of `dependencies`
/// declared in the workspace's membership.
fn workspace_with_dependencies(log: &mut TestLog, dependencies: &[(&str, &str)]) -> Ws {
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let (mountpoint, _client) = zfs_test_environment(log);
    let mut builder = WorkspaceFixture::builder();
    for member in MEMBERS {
        builder = builder.member(member);
    }
    for (repository, dependency) in dependencies {
        builder = builder.depends_on(*repository, *dependency);
    }
    let fixture = builder.project("trio", &MEMBERS).build().expect("fixture");
    let token = format!(
        "{}x{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    );
    for member in MEMBERS {
        fixture
            .commit_and_push(
                member,
                &[
                    ("build.sh", BUILD_SH),
                    ("src.txt", &format!("nsp4-src-{member}-{token}\n")),
                    (".gitignore", "target/\n"),
                ],
                "buildable",
            )
            .expect("commit");
    }
    fixture.commit_membership(MEMBERSHIP).expect("membership");
    let home = fixture.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // SAFETY: nextest runs each test in its own process; set before any
    // thread that reads the environment is started.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    }
    let zfs = tempfile::TempDir::new_in(&mountpoint).expect("a directory on the ZFS test dataset");
    let work = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("work dir");
    let dirs = PreparerDirs {
        cache_dir: work.path().join("cache"),
        state_dir: work.path().join("materializer-state"),
    };
    log.line(format!(
        "fixture {}, state {}, work {}, token {token}",
        fixture.base.display(),
        zfs.path().display(),
        work.path().display()
    ));
    Ws {
        fixture,
        mountpoint: mountpoint.canonicalize().expect("canonical mountpoint"),
        zfs,
        work,
        dirs,
        tenant: format!("org-nsp4-{}", std::process::id()),
        token,
    }
}

fn git_adapter() -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: "plain-git".to_string(),
        argv: vec![env!("CARGO_BIN_EXE_ah-git-materializer").to_string()],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    }
}

/// The production preparer of the plain Git adapter: pure operations in the
/// session sandbox, fetches unconfined (their confinement is WA5's test).
fn materializer(dirs: &PreparerDirs) -> ProjectMaterializerPreparer {
    ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(git_adapter()).expect("client"),
        dirs.clone(),
        PreparerOptions {
            isolation: Isolation::Sandbox,
            fall_back_to_unconfined: false,
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    )
}

fn preparer(ws: &Ws, mode: CacheMode) -> Preparer {
    let state = PreparationState::open(ws.state_dir()).expect("state");
    let backend = shipped_backend(&state, mode).expect("backend");
    let provider = subset_operations();
    let views = ah_session_subset::SessionSubsetStore::new(state.subsets_dir(), Some(provider))
        .expect("views");
    Preparer::new(
        state,
        materializer(&ws.dirs),
        Box::new(backend),
        views,
        ws.tenant.clone(),
    )
}

fn definition(ws: &Ws, mode: CacheMode, recipe: &str) -> StartingPointDefinition {
    let table = json!({
        "source": { "workspace": WORKSPACE, "subset": "trio" },
        "recipe": {
            "commands": [["sh", "-c", recipe]],
            "environment": { "NSP4_BUILD_LOG": ws.build_log().display().to_string() },
        },
        "cache": { "mode": mode.as_str() },
    });
    parse_definition("trio", &table, &BTreeSet::from(["plain-git".to_string()]))
        .unwrap_or_else(|refusals| panic!("definition: {refusals:?}"))
}

fn key() -> UpdaterKey {
    UpdaterKey::new(WORKSPACE, "trio", ENVIRONMENT, TRACKED_REFERENCE).expect("key")
}

/// Prepare the starting point `trio` with the backend of `mode`.
async fn prepare(ws: &Ws, preparer: &Preparer, mode: CacheMode, recipe: &str) -> Publication {
    let definition = definition(ws, mode, recipe);
    let heads = GitLsRemote::default();
    let request = PreparationRequest {
        definition: &definition,
        trusted: true,
        origin_scope: "db-workspace",
        environment: ENVIRONMENT,
        reference: TRACKED_REFERENCE,
        heads: &heads,
    };
    match preparer
        .maintain(&request, &ws.source(), WhenBusy::Wait)
        .await
        .expect("prepare")
    {
        PreparationOutcome::Prepared(publication) => publication,
        other => panic!("expected a new publication: {other:?}"),
    }
}

fn remaining_without_excluded() -> Vec<String> {
    MEMBERS.iter().filter(|m| **m != EXCLUDED).map(|m| m.to_string()).collect()
}

fn all_members() -> Vec<String> {
    MEMBERS.iter().map(|m| m.to_string()).collect()
}

/// Start a session of `trio` under `contraction` at `placement`.
async fn start(
    preparer: &Preparer,
    contraction: &ContractContraction,
    session: &str,
    placement: ExecutorPlacement,
) -> PreparedSession {
    preparer
        .start_session(&SessionStart {
            key: &key(),
            contraction,
            session_id: session.to_string(),
            placement,
            backend: SandboxKind::Local,
            host_os: "linux".to_string(),
        })
        .await
        .unwrap_or_else(|error| panic!("start session {session}: {error}"))
}

/// The lines in the build log, as `(repository, directory)`.
fn builds(ws: &Ws) -> Vec<(String, String)> {
    std::fs::read_to_string(ws.build_log())
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let (repo, dir) = line.split_once(' ').unwrap_or((line, ""));
            (repo.to_string(), dir.to_string())
        })
        .collect()
}

/// End every session instance and release every baseline of `preparer`,
/// then show nothing of them is left on the host.
fn teardown(preparer: &Preparer, log: &mut TestLog) {
    let views = preparer.views();
    for record in views.instances().unwrap() {
        if record.phase == ah_session_subset::InstancePhase::Published {
            views.end_session(&record.id).unwrap();
        }
    }
    let baselines: Vec<String> = views.baselines().unwrap().into_iter().map(|b| b.id).collect();
    let objects = zfs_objects_of(views);
    let report = views.cleanup(&baselines).unwrap();
    log.line(format!("teardown: {report:?}"));
    assert_eq!(
        report.removed_baselines.len(),
        baselines.len(),
        "{report:?}"
    );
    for object in &objects {
        let leftovers = zfs_names_containing(object);
        assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
    }
}

/// On a failing test, end every instance and release every baseline, so a
/// failure leaves no ZFS clone or snapshot behind on the shared test dataset.
struct ReleaseOnPanic<'a>(&'a Preparer);

impl Drop for ReleaseOnPanic<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let views = self.0.views();
        for record in views.instances().unwrap_or_default() {
            let _ = views.end_session(&record.id);
        }
        let ids: Vec<String> =
            views.baselines().unwrap_or_default().into_iter().map(|b| b.id).collect();
        let _ = views.cleanup(&ids);
    }
}

// ---------------------------------------------------------------------------
// The content scan, run inside the session sandbox
// ---------------------------------------------------------------------------

/// What one scan saw.
#[derive(Debug)]
struct Scan {
    /// `marker → names of the scanned locations it was found in`.
    hits: BTreeMap<String, BTreeSet<String>>,
    /// Probes that read something.
    readable: BTreeSet<String>,
    /// Probes that read nothing.
    denied: BTreeSet<String>,
    /// The whole output.
    output: String,
}

impl Scan {
    fn found(&self, marker: &str) -> bool {
        self.hits.get(marker).is_some_and(|places| !places.is_empty())
    }

    fn found_in(&self, marker: &str, place: &str) -> bool {
        self.hits.get(marker).is_some_and(|places| places.contains(place))
    }
}

/// Every place a session could reach the excluded repository through, for
/// the view of `session` derived from its baseline.
fn scan_locations(
    ws: &Ws,
    preparer: &Preparer,
    session: &PreparedSession,
) -> (Vec<(&'static str, PathBuf)>, String) {
    let root = session.view.session_root().to_path_buf();
    let baseline = preparer.views().baseline(&session.baseline_id).expect("baseline");
    let relative = baseline.root.strip_prefix(&ws.mountpoint).expect("baseline on the dataset");
    let mut clone_root = root.clone();
    for _ in relative.components() {
        clone_root.pop();
    }
    assert_eq!(
        clone_root.join(relative),
        root,
        "the session root is the clone's baseline"
    );
    let snapshot = ws
        .mountpoint
        .join(".zfs/snapshot")
        .join(
            baseline
                .snapshot_native
                .as_deref()
                .and_then(|name| name.split('@').nth(1))
                .expect("a ZFS snapshot"),
        )
        .join(relative);
    // The publication's baseline (the full one) is the developer's copy of
    // the excluded repository on every path.
    let full = preparer.state().publication(&key()).unwrap().expect("publication").baseline_id;
    let full_root = preparer.views().baseline(&full).expect("full baseline").root;
    let state_relative = ws
        .state_dir()
        .canonicalize()
        .unwrap()
        .strip_prefix(&ws.mountpoint)
        .unwrap()
        .to_path_buf();
    // Reading a snapshot directory automounts the snapshot, which then
    // stays busy (and cannot be released) for minutes after the test. An
    // enforced view hides it, so nothing is mounted; a focus view, where it
    // is readable by design, does not read it.
    let enforced = session.view.selection_isolation() == SelectionIsolation::Enforced;
    let mut locations = vec![
        ("session-root", root.clone()),
        ("preparation-state", ws.state_dir().canonicalize().unwrap()),
        ("full-baseline", full_root.clone()),
        ("clone", clone_root.clone()),
        ("materializer-cache", ws.dirs.cache_dir.clone()),
        ("materializer-state", ws.dirs.state_dir.clone()),
    ];
    if enforced {
        locations.push(("snapshot", snapshot.clone()));
    }
    let snapshot_probe = if enforced {
        format!("probe snapshot {}/{EXCLUDED}/src.txt", snapshot.display())
    } else {
        String::new()
    };
    let gamma_commit = ws.head(EXCLUDED);
    let probes = format!(
        r#"
probe original {root}/{EXCLUDED}/src.txt
probe parked {root}/.ah-parked/{EXCLUDED}/src.txt
probe parked_output {root}/.ah-parked/{EXCLUDED}/target/out.txt
probe full_baseline {full}/{EXCLUDED}/src.txt
probe full_baseline_output {full}/{EXCLUDED}/target/out.txt
{snapshot_probe}
probe_dir clone_backends {clone}/{state_relative}/backends
probe_dir backend_store {state}/backends
probe_dir materializer_cache {cache}
ln -s {root}/.ah-parked/{EXCLUDED} {root}/alpha/link-parked
ln -s {full}/{EXCLUDED} {root}/alpha/link-baseline
probe symlink_parked {root}/alpha/link-parked/src.txt
probe symlink_baseline {root}/alpha/link-baseline/src.txt
probe proc_root_baseline /proc/self/root{full}/{EXCLUDED}/src.txt
cp {root}/alpha/.git/objects/info/alternates {root}/alternates.saved 2>/dev/null || true
echo {full}/{EXCLUDED}/.git/objects >> {root}/alpha/.git/objects/info/alternates
if out=$(git -C {root}/alpha cat-file -p {gamma_commit} 2>/dev/null); then echo "READABLE:alternates:$out"; else echo "DENIED:alternates"; fi
rm -f {root}/alpha/link-parked {root}/alpha/link-baseline
if [ -f {root}/alternates.saved ]; then mv {root}/alternates.saved {root}/alpha/.git/objects/info/alternates; else rm -f {root}/alpha/.git/objects/info/alternates; fi
"#,
        root = root.display(),
        full = full_root.display(),
        clone = clone_root.display(),
        state_relative = state_relative.display(),
        state = ws.state_dir().canonicalize().unwrap().display(),
        cache = ws.dirs.cache_dir.display(),
    );
    (locations, probes)
}

/// The probe names [`scan_locations`] writes.
const PROBES: &[&str] = &[
    "original",
    "parked",
    "parked_output",
    "full_baseline",
    "full_baseline_output",
    "snapshot",
    "clone_backends",
    "backend_store",
    "materializer_cache",
    "symlink_parked",
    "symlink_baseline",
    "proc_root_baseline",
    "alternates",
];

const PROBE_HELPERS: &str = r#"
probe() { if out=$(cat "$2" 2>/dev/null); then echo "READABLE:$1:$out"; else echo "DENIED:$1"; fi; }
probe_dir() { if [ -n "$(ls -A "$2" 2>/dev/null)" ]; then echo "READABLE:$1:$(ls -A "$2" | tr '\n' ' ')"; else echo "DENIED:$1"; fi; }
"#;

/// Run `script` as a command in the session's sandbox (the view's hidden
/// paths hidden, `/` readable, the session root writable); its stdout.
async fn run_in_session(view: &PublishedSessionSubset, script: &str) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    let command = sandbox_core::SessionCommand::new(["sh", "-c", script])
        .current_dir(view.session_root())
        .env("PATH", path)
        .env("HOME", view.session_root().to_string_lossy());
    let child = view
        .launch_first_command(
            vec![PathBuf::from("/")],
            sandbox_core::SessionNetwork::Isolated {
                resolvable_hosts: vec![],
            },
            &command,
        )
        .await
        .expect("launch a command in the session sandbox");
    let output = child.wait_with_output().await.expect("wait for it");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.success(),
        "the session command failed: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// Scan every location and probe of `session` for every repository's
/// markers, inside the session sandbox.
async fn scan(ws: &Ws, preparer: &Preparer, session: &PreparedSession) -> Scan {
    let (locations, probes) = scan_locations(ws, preparer, session);
    let mut script = String::from(PROBE_HELPERS);
    for repo in MEMBERS {
        for marker in ws.markers(repo) {
            for (name, path) in &locations {
                script.push_str(&format!(
                    "if grep -rqaF -e '{marker}' '{}' 2>/dev/null; then echo 'HIT:{marker}:{name}'; fi\n",
                    path.display()
                ));
            }
        }
    }
    script.push_str(&probes);
    let output = run_in_session(&session.view, &script).await;
    let mut hits: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut readable = BTreeSet::new();
    let mut denied = BTreeSet::new();
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("HIT:") {
            let (marker, place) = rest.rsplit_once(':').unwrap();
            hits.entry(marker.to_string()).or_default().insert(place.to_string());
        } else if let Some(rest) = line.strip_prefix("READABLE:") {
            readable.insert(rest.split(':').next().unwrap().to_string());
        } else if let Some(name) = line.strip_prefix("DENIED:") {
            denied.insert(name.to_string());
        }
    }
    let enforced = session.view.selection_isolation() == SelectionIsolation::Enforced;
    for probe in PROBES.iter().filter(|p| enforced || **p != "snapshot") {
        assert!(
            readable.contains(*probe) != denied.contains(*probe),
            "probe {probe} ran once: {output}"
        );
    }
    Scan {
        hits,
        readable,
        denied,
        output,
    }
}

/// Assert the excluded repository is unreachable through every scanned
/// location and probe, and the remaining ones are present in the session
/// root and its cache store (the vacuity guard on the contracted view).
fn assert_contracted_scan(ws: &Ws, scan: &Scan, what: &str) {
    for marker in ws.markers(EXCLUDED) {
        assert!(
            !scan.found(&marker),
            "{what}: the excluded marker {marker} is readable in {:?}:\n{}",
            scan.hits.get(&marker),
            scan.output
        );
    }
    for probe in PROBES {
        assert!(
            scan.denied.contains(*probe),
            "{what}: probe {probe} reached the excluded repository:\n{}",
            scan.output
        );
    }
    for repo in ["alpha", "beta"] {
        for marker in ws.markers(repo) {
            assert!(
                scan.found_in(&marker, "session-root"),
                "{what}: vacuity: {marker} of the remaining {repo} is not in the session:\n{}",
                scan.output
            );
        }
    }
}

/// The identities the session's cache store holds.
fn cache_identities(session: &PreparedSession) -> BTreeSet<String> {
    Store::open(&session.cache_dir)
        .expect("cache store")
        .artifact_identities()
        .expect("list")
        .into_iter()
        .collect()
}

/// What a cache store holding exactly `session`'s artifact lists: the
/// artifact and, for a combined one, its parts (a bundle carries an
/// artifact with its parents' contents).
fn exactly_the_session_artifact(session: &PreparedSession) -> BTreeSet<String> {
    std::iter::once(session.artifact.identity.clone())
        .chain(session.artifact.parents.iter().map(|part| part.identity.clone()))
        .collect()
}

/// Whether some file below `dir` contains `needle`.
fn tree_contains(dir: &Path, needle: &str) -> bool {
    let output = std::process::Command::new("grep")
        .args(["-rqaF", "-e", needle])
        .arg(dir)
        .status()
        .expect("run grep");
    output.success()
}

/// A fresh backend of `mode` over an empty store produces over `members`
/// of `publication`'s descriptor from `workspace_root`; its identity.
fn fresh_production(
    ws: &Ws,
    publication: &Publication,
    mode: CacheMode,
    members: &[String],
    workspace_root: &Path,
) -> String {
    let store = tempfile::TempDir::new_in(ws.work.path()).expect("fresh store");
    let backend = shipped_backend_at(store.path(), mode).expect("fresh backend");
    let descriptor = publication.descriptor.as_deref().expect("descriptor");
    let (configuration, toolchain) = produce_inputs(descriptor).expect("inputs");
    let members: BTreeMap<String, Member> = members
        .iter()
        .map(|id| {
            let entry = &descriptor.inputs.commit_map[id];
            (
                id.clone(),
                Member {
                    revision: entry.commit.clone(),
                    path: entry.path.clone(),
                },
            )
        })
        .collect();
    backend
        .produce(ProduceParams {
            tenant: ws.tenant.clone(),
            members,
            configuration,
            toolchain,
            workspace_root: workspace_root.to_string_lossy().into_owned(),
        })
        .expect("fresh produce")
        .identity
}

// ---------------------------------------------------------------------------
// e2e_nsp4_contracted_session_reads_no_excluded_bytes
// ---------------------------------------------------------------------------

/// A composable three-member starting point; a hosted session excluding
/// `gamma` reads no byte of it through any location or probe, gets the
/// `contract`ed artifact (the identity of a fresh production over the
/// remaining two), and builds warm. The full view finds all three markers;
/// a focus view reads the developer's copies.
/// @tag nsp4
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp4_contracted_session_reads_no_excluded_bytes() {
    let mut log = TestLog::new("e2e_nsp4_contracted_session_reads_no_excluded_bytes");
    let ws = workspace(&mut log);
    let preparer = preparer(&ws, CacheMode::Composable);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(&ws, &preparer, CacheMode::Composable, RECIPE_PER_REPOSITORY).await;
    log.line(format!("publication: {publication:?}"));
    assert_eq!(publication.closure, all_members());
    let builds_after_preparation = builds(&ws);

    // Vacuity guard: the full hosted view holds all three repositories'
    // markers, in its tree and in its cache store.
    let full_record = plan_contraction(&publication, &all_members(), None).expect("full");
    assert!(full_record.is_empty());
    let full = start(
        &preparer,
        &full_record,
        "nsp4-full",
        ExecutorPlacement::Hosted,
    )
    .await;
    assert_eq!(full.cache_path, CachePath::Unchanged);
    assert_eq!(full.artifact.identity, publication.artifact);
    let full_scan = scan(&ws, &preparer, &full).await;
    log.line(format!("full scan:\n{}", full_scan.output));
    for repo in MEMBERS {
        for marker in ws.markers(repo) {
            assert!(
                full_scan.found_in(&marker, "session-root"),
                "vacuity: the full view holds {marker}:\n{}",
                full_scan.output
            );
        }
        assert!(
            tree_contains(&full.cache_dir, &ws.output_marker(repo)),
            "vacuity: the full cache store holds {repo}'s outputs"
        );
    }
    preparer.end_session(&key(), &full).expect("end the full session");

    // The hosted contracted session.
    let record = plan_contraction(
        &publication,
        &remaining_without_excluded(),
        Some("the agent is not admissible on gamma"),
    )
    .expect("contraction");
    assert_eq!(record.removed_repositories, vec![EXCLUDED.to_string()]);
    assert_eq!(
        record.removed_artifacts,
        vec![publication.member_artifacts[EXCLUDED].clone()]
    );
    let session = start(&preparer, &record, "nsp4-hosted", ExecutorPlacement::Hosted).await;
    log.line(format!(
        "contracted: {:?} {:?} hidden {:?}",
        session.cache_path,
        session.artifact,
        session.view.hidden_paths()
    ));
    assert_eq!(session.cache_path, CachePath::Contracted);
    assert_eq!(
        session.view.selection_isolation(),
        SelectionIsolation::Enforced
    );
    assert_eq!(
        session.baseline_id, publication.baseline_id,
        "the warm baseline"
    );
    let scan_contracted = scan(&ws, &preparer, &session).await;
    log.line(format!("contracted scan:\n{}", scan_contracted.output));
    assert_contracted_scan(&ws, &scan_contracted, "hosted");

    // A build in the session rebuilds no remaining member.
    let session_log = session.view.session_root().join(".session-builds.log");
    let built = run_in_session(
        &session.view,
        &format!(
            "export NSP4_BUILD_LOG={}; {RECIPE_PER_REPOSITORY}",
            session_log.display()
        ),
    )
    .await;
    log.line(format!("session build: {built}"));
    for repo in ["alpha", "beta"] {
        assert!(built.contains(&format!("up-to-date {repo}")), "{built}");
    }
    assert!(!built.contains(EXCLUDED), "{built}");
    assert!(!session_log.exists(), "the session rebuilt something");
    assert_eq!(
        builds(&ws),
        builds_after_preparation,
        "nothing was built for it"
    );

    // The session's artifact is `contract`'s: the identity of a fresh
    // production over the remaining two, and the only one its cache holds.
    let members: Vec<&String> = session.artifact.members.keys().collect();
    assert_eq!(members, vec!["alpha", "beta"]);
    assert_ne!(session.artifact.identity, publication.artifact);
    let baseline_root = preparer.views().baseline(&publication.baseline_id).unwrap().root;
    let fresh = fresh_production(
        &ws,
        &publication,
        CacheMode::Composable,
        &remaining_without_excluded(),
        &baseline_root,
    );
    assert_eq!(session.artifact.identity, fresh);
    assert_eq!(
        cache_identities(&session),
        exactly_the_session_artifact(&session)
    );
    let recorded = preparer.state().records().unwrap().get(&session.artifact.identity).unwrap();
    assert!(
        recorded.is_some_and(|r| r.starting_points.contains("trio")),
        "the contracted artifact is recorded"
    );

    // Negative control: a focus (developer) view reads the developer's
    // copies, and says so.
    let focus = start(
        &preparer,
        &record,
        "nsp4-focus",
        ExecutorPlacement::Developer,
    )
    .await;
    assert_eq!(focus.view.selection_isolation(), SelectionIsolation::Focus);
    assert_eq!(focus.view.selection_isolation().as_str(), "focus");
    let focus_scan = scan(&ws, &preparer, &focus).await;
    log.line(format!("focus scan:\n{}", focus_scan.output));
    for marker in ws.markers(EXCLUDED) {
        assert!(
            focus_scan.found_in(&marker, "full-baseline"),
            "focus: the developer's copy is readable:\n{}",
            focus_scan.output
        );
        assert!(
            !focus_scan.found_in(&marker, "session-root"),
            "focus: the parked repository stays hidden:\n{}",
            focus_scan.output
        );
    }
    for readable in [
        "full_baseline",
        "symlink_baseline",
        "proc_root_baseline",
        "backend_store",
    ] {
        assert!(focus_scan.readable.contains(readable), "focus {readable}");
    }
    for hidden in ["original", "parked", "symlink_parked"] {
        assert!(focus_scan.denied.contains(hidden), "focus {hidden}");
    }

    preparer.end_session(&key(), &session).unwrap();
    preparer.end_session(&key(), &focus).unwrap();
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// e2e_nsp4_whole_workspace_backend_rebuilds_after_contraction
// ---------------------------------------------------------------------------

/// A whole-workspace starting point whose recipe writes a workspace-level
/// output: the contracted session gets a new artifact and baseline built
/// over the remaining selection (the slower path, reported), never the
/// original, and reads no excluded byte.
/// @tag nsp4
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp4_whole_workspace_backend_rebuilds_after_contraction() {
    let mut log = TestLog::new("e2e_nsp4_whole_workspace_backend_rebuilds_after_contraction");
    let ws = workspace(&mut log);
    let preparer = preparer(&ws, CacheMode::WholeWorkspace);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(
        &ws,
        &preparer,
        CacheMode::WholeWorkspace,
        RECIPE_WHOLE_WORKSPACE,
    )
    .await;
    log.line(format!("publication: {publication:?}"));

    // Vacuity guard: the artifact before contraction holds the excluded
    // repository's bytes.
    let bundle = ws.work.path().join("original.bundle");
    preparer
        .backend()
        .export(ExportParams {
            artifacts: vec![publication.artifact.clone()],
            destination: bundle.display().to_string(),
            delivery: None,
        })
        .expect("export the original artifact");
    let bytes = std::fs::read(&bundle).unwrap();
    for marker in ws.markers(EXCLUDED) {
        assert!(
            bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "vacuity: the original artifact holds {marker}"
        );
    }
    let builds_before = builds(&ws);

    let record = plan_contraction(
        &publication,
        &remaining_without_excluded(),
        Some("the agent is not admissible on gamma"),
    )
    .expect("contraction");
    assert_eq!(record.rebuilt_artifacts, vec![publication.artifact.clone()]);
    assert!(record.removed_artifacts.is_empty());
    let session = start(&preparer, &record, "nsp4-ww", ExecutorPlacement::Hosted).await;
    log.line(format!(
        "session: {:?} {:?}",
        session.cache_path, session.artifact
    ));

    // The slower path, reported, with a new identity over the remaining
    // selection; the original is not served.
    match &session.cache_path {
        CachePath::Rebuilt { reason } => assert!(reason.contains("whole-workspace"), "{reason}"),
        other => panic!("a whole-workspace contraction is rebuilt: {other:?}"),
    }
    assert_ne!(session.artifact.identity, publication.artifact);
    let members: Vec<&String> = session.artifact.members.keys().collect();
    assert_eq!(members, vec!["alpha", "beta"]);
    assert_eq!(
        cache_identities(&session),
        exactly_the_session_artifact(&session)
    );
    assert_ne!(
        session.baseline_id, publication.baseline_id,
        "a contracted baseline"
    );
    let contracted = preparer.views().baseline(&session.baseline_id).unwrap();
    let ids: Vec<&str> = contracted.repositories.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["alpha", "beta"],
        "built from the remaining selection"
    );
    assert!(!contracted.root.join(EXCLUDED).exists());
    // Built: the backend and the contracted baseline each built alpha and
    // beta once more, gamma never.
    let new_builds: Vec<(String, String)> =
        builds(&ws).into_iter().skip(builds_before.len()).collect();
    log.line(format!("new builds: {new_builds:?}"));
    let built: Vec<&str> = new_builds.iter().map(|(repo, _)| repo.as_str()).collect();
    assert_eq!(
        built.iter().filter(|r| **r == "alpha").count(),
        2,
        "{new_builds:?}"
    );
    assert_eq!(
        built.iter().filter(|r| **r == "beta").count(),
        2,
        "{new_builds:?}"
    );
    assert!(!built.contains(&EXCLUDED), "{new_builds:?}");

    let fresh = fresh_production(
        &ws,
        &publication,
        CacheMode::WholeWorkspace,
        &remaining_without_excluded(),
        &contracted.root,
    );
    assert_eq!(
        session.artifact.identity, fresh,
        "a production over the remaining two"
    );
    // The workspace-level output is the remaining selection's.
    let combined =
        std::fs::read_to_string(session.view.session_root().join("combined.txt")).unwrap();
    assert!(combined.contains(&ws.output_marker("alpha")), "{combined}");
    assert!(
        !combined.contains(&ws.output_marker(EXCLUDED)),
        "{combined}"
    );

    let scan_contracted = scan(&ws, &preparer, &session).await;
    log.line(format!("contracted scan:\n{}", scan_contracted.output));
    assert_contracted_scan(&ws, &scan_contracted, "whole-workspace");

    preparer.end_session(&key(), &session).unwrap();
    assert!(
        !preparer.views().has_baseline(&session.baseline_id).unwrap(),
        "an unused contracted baseline is released with its session"
    );
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// e2e_nsp4_contracted_image_has_no_excluded_bytes_in_any_layer
// ---------------------------------------------------------------------------

/// The layer blobs of the OCI layout at `layout`, read whole.
fn layer_bytes(layout: &Path) -> Vec<Vec<u8>> {
    OciLayoutImageBuilder::layer_blobs(layout)
        .expect("verified layers")
        .iter()
        .map(|blob| std::fs::read(blob).expect("read a layer"))
        .collect()
}

fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle)
}

/// The contracted starting point's image, built by the local image adapter
/// from the contraction's layer plan, holds no byte of the excluded
/// repository in any layer: neither its markers nor its files' contents.
/// The full image holds them.
/// @tag nsp4
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp4_contracted_image_has_no_excluded_bytes_in_any_layer() {
    let mut log = TestLog::new("e2e_nsp4_contracted_image_has_no_excluded_bytes_in_any_layer");
    let ws = workspace(&mut log);
    let preparer = preparer(&ws, CacheMode::Composable);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(&ws, &preparer, CacheMode::Composable, RECIPE_PER_REPOSITORY).await;
    let images = OciLayoutImageBuilder::new(ws.zfs.path().join("images"));
    let excluded_root = preparer.views().baseline(&publication.baseline_id).unwrap().root;
    // The excluded repository's file contents, read from the baseline.
    let excluded_contents: Vec<Vec<u8>> = ["src.txt", "target/out.txt"]
        .iter()
        .map(|file| std::fs::read(excluded_root.join(EXCLUDED).join(file)).unwrap())
        .collect();

    let to_layers = |layers: Vec<ah_named_starting_points::ImageLayerSource>| {
        layers
            .into_iter()
            .map(|layer| OciLayerSource {
                source: layer.source,
                target: PathBuf::from(layer.target),
            })
            .collect::<Vec<_>>()
    };

    // Vacuity guard: the full image holds the excluded repository.
    let full_record = plan_contraction(&publication, &all_members(), None).unwrap();
    let full = start(
        &preparer,
        &full_record,
        "nsp4-image-full",
        ExecutorPlacement::Developer,
    )
    .await;
    let full_layers = preparer.contracted_image_layers(&full).expect("full layers");
    let full_image = images.build("trio-full", &to_layers(full_layers)).expect("full image");
    let full_bytes = layer_bytes(Path::new(&full_image.provider_native_ref.reference));
    assert_eq!(full_bytes.len(), 4, "three repositories and the cache");
    for marker in ws.markers(EXCLUDED) {
        assert!(
            full_bytes.iter().any(|layer| holds(layer, marker.as_bytes())),
            "vacuity: the full image holds {marker}"
        );
    }
    preparer.end_session(&key(), &full).unwrap();

    // The contracted image.
    let record = plan_contraction(
        &publication,
        &remaining_without_excluded(),
        Some("not admissible"),
    )
    .unwrap();
    let session = start(
        &preparer,
        &record,
        "nsp4-image",
        ExecutorPlacement::Developer,
    )
    .await;
    let layers = preparer.contracted_image_layers(&session).expect("layers");
    log.line(format!("contracted layers: {layers:?}"));
    let targets: Vec<String> = layers.iter().map(|l| l.target.clone()).collect();
    let image = images.build("trio-contracted", &to_layers(layers)).expect("contracted image");
    log.line(format!("contracted image: {image:?}"));
    let bytes = layer_bytes(Path::new(&image.provider_native_ref.reference));
    for (index, layer) in bytes.iter().enumerate() {
        for marker in ws.markers(EXCLUDED) {
            assert!(
                !holds(layer, marker.as_bytes()),
                "layer {index} holds the excluded marker {marker}"
            );
        }
        for content in &excluded_contents {
            assert!(
                !holds(layer, content),
                "layer {index} holds the excluded repository's file contents"
            );
        }
    }
    // Checked after the content scan, so the scan is what any extra layer
    // (a deletion on top of the full image's layers) fails first.
    assert_eq!(targets, vec!["alpha", "beta", SESSION_CACHE_DIR]);
    assert_eq!(bytes.len(), 3);
    // The remaining repositories are in it.
    for repo in ["alpha", "beta"] {
        assert!(
            bytes.iter().any(|layer| holds(layer, ws.output_marker(repo).as_bytes())),
            "the image holds {repo}"
        );
    }
    preparer.end_session(&key(), &session).unwrap();
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// e2e_nsp4_contraction_record_is_in_the_admitted_contract
// ---------------------------------------------------------------------------

/// Seal `record` into a contract, store it, read it back verified, and
/// return the contraction the stored contract carries.
async fn admit(
    db: &ah_local_db::Database,
    record: &ContractContraction,
    name: &str,
) -> ContractContraction {
    let sealed = seal(
        &resolve_contract(&LaunchSettings::default()),
        &SealInputs {
            contraction: Some(Box::new(record.clone())),
            policy_revision: policy_revision([]),
            ..SealInputs::default()
        },
    )
    .unwrap_or_else(|diagnostics| panic!("{name}: sealing refused: {diagnostics:?}"));
    let contract_id = format!("ctr_nsp4_{name}");
    let session_id = format!("nsp4-session-{name}");
    let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await.expect("tx");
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
            task_id: None,
            // A contract is recorded for a task or a session.
            session_id: Some(&session_id),
            parent_contract_id: None,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await
    .expect("store the contract");
    tx.commit().await.expect("commit");
    assert!(matches!(
        outcome,
        ah_local_db::ContractInsertOutcome::Inserted(_)
    ));
    let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await.expect("tx");
    let stored = ah_local_db::ExecutionContracts::get(
        tx.as_mut(),
        ah_local_db::DEFAULT_TENANT_ID,
        &contract_id,
    )
    .await
    .expect("read")
    .expect("stored");
    tx.commit().await.expect("commit");
    let contract = verify_stored(&stored.digest, &stored.document).expect("verified");
    *contract.contraction.expect("the admitted contract carries the contraction")
}

/// The admitted contract carries the removed repositories, the cache
/// artifacts removed or rebuilt and the reason, and the session is prepared
/// from it; a full selection records an empty contraction.
/// @tag nsp4
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp4_contraction_record_is_in_the_admitted_contract() {
    let mut log = TestLog::new("e2e_nsp4_contraction_record_is_in_the_admitted_contract");
    let ws = workspace(&mut log);
    let db = ah_local_db::Database::open_in_memory().await.expect("database");
    let preparer = preparer(&ws, CacheMode::Composable);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(&ws, &preparer, CacheMode::Composable, RECIPE_PER_REPOSITORY).await;
    let reason = "the agent may see open-source repositories only";

    let record =
        plan_contraction(&publication, &remaining_without_excluded(), Some(reason)).unwrap();
    let admitted = admit(&db, &record, "contracted").await;
    log.line(format!("admitted: {admitted:?}"));
    assert_eq!(admitted, record);
    assert_eq!(admitted.starting_point, "trio");
    assert_eq!(admitted.artifact, publication.artifact);
    assert_eq!(admitted.cache_mode, "composable");
    assert_eq!(
        admitted.remaining_repositories,
        remaining_without_excluded()
    );
    assert_eq!(admitted.removed_repositories, vec![EXCLUDED.to_string()]);
    assert_eq!(
        admitted.removed_artifacts,
        vec![publication.member_artifacts[EXCLUDED].clone()]
    );
    assert!(admitted.rebuilt_artifacts.is_empty());
    assert_eq!(admitted.reason.as_deref(), Some(reason));
    // The session is prepared from the admitted record.
    let session = start(
        &preparer,
        &admitted,
        "nsp4-admitted",
        ExecutorPlacement::Hosted,
    )
    .await;
    assert_eq!(session.contraction, admitted);
    assert_eq!(session.cache_path, CachePath::Contracted);
    assert!(
        !session
            .artifact
            .parents
            .iter()
            .any(|part| admitted.removed_artifacts.contains(&part.identity)),
        "the removed artifact is not in the session's artifact"
    );
    // A record that does not match the publication is refused before
    // anything is prepared.
    let mut stale = admitted.clone();
    stale.artifact = "another-artifact".to_string();
    let instances_before = preparer.views().instances().unwrap().len();
    let refused = preparer
        .start_session(&SessionStart {
            key: &key(),
            contraction: &stale,
            session_id: "nsp4-stale".to_string(),
            placement: ExecutorPlacement::Hosted,
            backend: SandboxKind::Local,
            host_os: "linux".to_string(),
        })
        .await
        .expect_err("a stale record is refused");
    assert!(refused.to_string().contains("does not match"), "{refused}");
    assert_eq!(
        preparer.views().instances().unwrap().len(),
        instances_before
    );

    // Negative control: a session over the full selection records an empty
    // contraction.
    let full = plan_contraction(&publication, &all_members(), None).unwrap();
    let admitted_full = admit(&db, &full, "full").await;
    log.line(format!("admitted full: {admitted_full:?}"));
    assert!(admitted_full.is_empty(), "{admitted_full:?}");
    assert_eq!(admitted_full.remaining_repositories, all_members());
    let full_session = start(
        &preparer,
        &admitted_full,
        "nsp4-full",
        ExecutorPlacement::Hosted,
    )
    .await;
    assert_eq!(full_session.cache_path, CachePath::Unchanged);
    assert_eq!(full_session.artifact.identity, publication.artifact);

    preparer.end_session(&key(), &session).unwrap();
    preparer.end_session(&key(), &full_session).unwrap();
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// e2e_nsp4_cut_dependency_is_refused_on_both_paths
// ---------------------------------------------------------------------------

/// The dependency edge the cut-dependency fixture declares.
const DEPENDENT: &str = "alpha";

/// The entries of `dir`, sorted (an absent directory has none).
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|read| {
            read.filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// One backend mode of [`e2e_nsp4_cut_dependency_is_refused_on_both_paths`]:
/// the fixture's `alpha → gamma` edge is in the plan of the full selection
/// (vacuity guard); keeping `alpha` while removing `gamma` is refused naming
/// the edge, before anything is prepared; removing the independent `beta`
/// still starts a session on the path of `mode`.
async fn cut_dependency_case(mode: CacheMode, recipe: &str, expected_path: fn(&CachePath) -> bool) {
    let name = format!("e2e_nsp4_cut_dependency_{}", mode.as_str());
    let mut log = TestLog::new(&name);
    let ws = workspace_with_dependencies(&mut log, &[(DEPENDENT, EXCLUDED)]);
    let preparer = preparer(&ws, mode);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(&ws, &preparer, mode, recipe).await;
    log.line(format!("publication: {publication:?}"));
    assert_eq!(publication.closure, all_members());

    // Vacuity guard: the materializer's plan of the full selection holds the
    // fixture's edge, and planning the remaining selection widens it to the
    // removed repository; the refusal below is about a real dependency.
    let snapshot_id = publication.snapshot_id.as_deref().expect("snapshot id");
    let snapshot = SnapshotStore::new(&ws.dirs.state_dir)
        .get(snapshot_id)
        .expect("snapshot store")
        .expect("the publication's snapshot");
    let planner = materializer(&ws.dirs);
    let full_plan = planner.plan(&snapshot, &["trio".to_string()], None).await.expect("plan").plan;
    let dependent = full_plan.repository(DEPENDENT).expect("alpha planned");
    assert_eq!(
        dependent.depends_on,
        vec![EXCLUDED.to_string()],
        "vacuity: the fixture declares {DEPENDENT} → {EXCLUDED}"
    );
    let kept = vec![DEPENDENT.to_string(), "beta".to_string()];
    let widened = planner
        .plan(&snapshot, &["trio".to_string()], Some(&kept))
        .await
        .expect("plan of the remaining selection")
        .plan;
    assert!(
        widened.repository(EXCLUDED).is_some(),
        "vacuity: planning {kept:?} widens the closure to {EXCLUDED}"
    );

    // Removing gamma while keeping alpha is refused, naming the edge, and
    // nothing is prepared: no instance (so no session root and no ZFS
    // clone), no baseline beyond the publication's, no new root, no
    // artifact record.
    let roots_before = entries(&preparer.state().roots_dir());
    let records_before = entries(&ws.state_dir().join("artifacts"));
    let record = plan_contraction(
        &publication,
        &kept,
        Some("the agent is not admissible on gamma"),
    )
    .expect("the record (admission does not plan the closure)");
    assert_eq!(record.removed_repositories, vec![EXCLUDED.to_string()]);
    let session_id = format!("nsp4-cut-{}", mode.as_str());
    let refused = preparer
        .start_session(&SessionStart {
            key: &key(),
            contraction: &record,
            session_id: session_id.clone(),
            placement: ExecutorPlacement::Hosted,
            backend: SandboxKind::Local,
            host_os: "linux".to_string(),
        })
        .await
        .expect_err("a cut dependency is refused");
    let message = refused.to_string();
    log.line(format!("refused: {message}"));
    assert!(
        message.contains(&format!("{DEPENDENT} → {EXCLUDED}")),
        "the refusal names the edge: {message}"
    );
    assert!(
        preparer.views().instances().unwrap().is_empty(),
        "no session instance"
    );
    let baselines: Vec<String> =
        preparer.views().baselines().unwrap().into_iter().map(|b| b.id).collect();
    assert_eq!(
        baselines,
        vec![publication.baseline_id.clone()],
        "no new baseline"
    );
    assert_eq!(
        entries(&preparer.state().roots_dir()),
        roots_before,
        "no new root"
    );
    assert_eq!(
        entries(&ws.state_dir().join("artifacts")),
        records_before,
        "no new artifact record"
    );
    let instances = preparer.views().instances().unwrap();
    assert!(
        instances.iter().all(|record| record.session_id != session_id),
        "no instance, so no branch: {instances:?}"
    );

    // Negative control: removing the independent beta starts a session on
    // the path of the mode.
    let kept = vec![DEPENDENT.to_string(), EXCLUDED.to_string()];
    let record = plan_contraction(
        &publication,
        &kept,
        Some("the agent is not admissible on beta"),
    )
    .expect("record");
    let session = start(
        &preparer,
        &record,
        &format!("nsp4-uncut-{}", mode.as_str()),
        ExecutorPlacement::Hosted,
    )
    .await;
    log.line(format!("uncut: {:?}", session.cache_path));
    assert!(
        expected_path(&session.cache_path),
        "{:?}",
        session.cache_path
    );
    let members: Vec<&String> = session.artifact.members.keys().collect();
    assert_eq!(members, vec![DEPENDENT, EXCLUDED]);
    preparer.end_session(&key(), &session).unwrap();
    teardown(&preparer, &mut log);
}

/// A fixture where `alpha` depends on `gamma`: a contraction keeping `alpha`
/// and removing `gamma` is refused on the composable path (which would
/// otherwise reuse the warm baseline holding gamma-derived bytes) and on the
/// whole-workspace (rebuild) path alike, naming the edge, with nothing
/// prepared; removing the independent `beta` still succeeds on both.
/// @tag nsp4
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp4_cut_dependency_is_refused_on_both_paths() {
    cut_dependency_case(CacheMode::Composable, RECIPE_PER_REPOSITORY, |path| {
        *path == CachePath::Contracted
    })
    .await;
    cut_dependency_case(CacheMode::WholeWorkspace, RECIPE_WHOLE_WORKSPACE, |path| {
        matches!(path, CachePath::Rebuilt { .. })
    })
    .await;
}
