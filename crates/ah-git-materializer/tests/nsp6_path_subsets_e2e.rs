// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP6 end-to-end: monorepo path subsets, focus-only in version 1
//! (`specs/Named-Starting-Points.md` § "Monorepo path subsets (NSP6)",
//! NSP-AREQ11; campaign `milestones/2026-11-13-Named-Starting-Points.milestones.org`,
//! NSP6 verification).
//!
//! Everything is real: a workspace whose one repository `mono` is a monorepo
//! of three Rust packages (`packages/alpha`, `beta`, `gamma`) that each
//! include the shared library `libs/core`, declared as their build input in
//! the membership file's `path-inputs`; a local bare `file://` remote; this
//! crate's plain Git materializer driven through the production preparer;
//! the shipped cache backends over stores on disk; WA3's baselines captured
//! as ZFS snapshots through this checkout's snapshots daemon on the ZFS test
//! dataset (`specs/Test-Filesystem.md` § "Real-ZFS tests stay on the test
//! dataset"); session subsets cloned from them; and every command a session
//! runs (Git, the compiler, the tests, the scan) run inside the Linux session
//! sandbox with the view's hidden paths. Each package is compiled by the real
//! `rustc`, and its unit test compiled with `rustc --test` and run. Every test
//! fails, naming the remedy, when the ZFS test dataset or the daemon is
//! missing; none skips.
//!
//! **The oracle is content** (the campaign's "Test practice"): each
//! package's source holds a unique lowercase marker and its build writes the
//! uppercase form (its output marker) to `target/out.txt`, by running the
//! compiled program. A path subset is focus-only: the repository's Git object
//! store holds every package's sources (zlib-compressed), so the scans look
//! for output markers, which only a build of that package writes.
//!
//! # Mocks
//!
//! - `allowed_mocks`: `OlderRevision`, a transport over the shipped
//!   composable backend that reports an earlier cache-backend schema
//!   revision in `describe` and answers what that revision did not define as
//!   a backend of it would (`contract` with `paths` is refused as an unknown
//!   parameter), recording every request. Justification: no backend of
//!   revision 1 exists any more (the shipped ones report 3), and the
//!   property (`specs/Named-Starting-Points.md` § "The backend contract",
//!   "Versioning": a path subset of a revision-1 backend's artifact takes the
//!   rebuild path, and `paths` is never sent to it) is what the preparer
//!   sends such a backend, which only the transport can record. Every
//!   operation is answered by the real shipped backend through the wire form
//!   (`ah_cache_algebra::client::WireBackend`), as the conformance suite's
//!   revision test does (`ah-cache-algebra/tests/nsp7_conformance_revisions.rs`).
//!
//! Nothing else: no hook replaces production code, and the falsifying
//! mutations of the verification entries are applied to the source by hand
//! and reverted (recorded in the campaign file).
//!
//! The session sandbox and the ZFS daemon are Linux-only, so the file is too.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::client::{InProcessTransport, Transport, WireBackend};
use ah_cache_algebra::protocol::{CONTRACT_PATHS_SCHEMA_VERSION, CacheMode};
use ah_cache_algebra::reference::StoreBackend;
use ah_domain_types::sandbox::SandboxKind;
use ah_execution_profiles::admission::{SealInputs, policy_revision, seal};
use ah_execution_profiles::contract::{LaunchSettings, resolve_contract};
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_named_starting_points::prepare::{TRACKED_REFERENCE, shipped_backend};
use ah_named_starting_points::{
    CachePath, GitLsRemote, PreparationOutcome, PreparationRequest, PreparationState, PrepareError,
    PreparedSession, Preparer, Publication, SessionStart, StartingPointDefinition, UpdaterKey,
    WhenBusy, parse_definition, plan_contraction, plan_path_contraction,
};
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::protocol::{PROTOCOL_VERSION, PathSelection, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use ah_rest_api_contract::ContractContraction;
use ah_rest_server::subset_operations::AhSubsetOperations;
use ah_session_subset::{
    ExecutorPlacement, PublishedSessionSubset, SelectionIsolation, SessionSubsetError,
    SessionSubsetRequest, SubsetOperations, ViewPathFocus,
};
use serde_json::json;

const MEMBERSHIP: &str = ".agents/projects.toml";
const WORKSPACE: &str = "ws_01JC0000000000000000000000";
const ENVIRONMENT: &str = "linux-local";
const REPOSITORY: &str = "mono";
const PACKAGES: [&str; 3] = ["alpha", "beta", "gamma"];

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
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("nsp6");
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
// The monorepo
// ---------------------------------------------------------------------------

/// The shared library every package includes: a build input of each.
const CORE_RS: &str = "pub fn shout(text: &str) -> String {\n    text.to_uppercase()\n}\n";

/// A package's build: compile it with `rustc` and run it, which writes the
/// package's output marker to `target/out.txt`, unless the output is newer
/// than the source; each real build is logged to `$NSP6_BUILD_LOG`.
const BUILD_SH: &str = r#"#!/bin/sh
set -e
if [ -f target/out.txt ] && [ target/out.txt -nt src/main.rs ]; then
  echo "up-to-date $(basename "$PWD")"
  exit 0
fi
mkdir -p target
rustc --edition 2021 -o target/package src/main.rs
./target/package > target/out.txt
echo "$(basename "$PWD") $PWD" >> "$NSP6_BUILD_LOG"
"#;

/// The recipe, run at the workspace root: build every package the working
/// tree holds (a sparse tree holds only the selected ones).
const RECIPE: &str =
    "cd mono && for d in packages/*/; do (cd \"$d\" && sh build.sh) || exit 1; done";

/// Compile the package's unit test with `rustc --test` and run it.
fn test_script(package: &str) -> String {
    format!(
        "cd {REPOSITORY}/packages/{package} && sh build.sh && \
         rustc --edition 2021 --test -o target/tests src/main.rs && ./target/tests"
    )
}

fn main_rs(marker: &str) -> String {
    format!(
        r#"#[path = "../../../libs/core/core.rs"]
mod core;

const MARKER: &str = "{marker}";

fn main() {{
    println!("{{}}", core::shout(MARKER));
}}

#[cfg(test)]
mod tests {{
    #[test]
    fn the_package_shouts_its_marker() {{
        assert_eq!(super::core::shout(super::MARKER), super::MARKER.to_uppercase());
    }}
}}
"#
    )
}

struct Ws {
    fixture: WorkspaceFixture,
    /// The ZFS test dataset's mount point.
    mountpoint: PathBuf,
    /// On the ZFS test dataset: the preparation state.
    zfs: tempfile::TempDir,
    /// Outside ZFS: the materializer preparer's cache and state, the build
    /// log.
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

    /// `package`'s source marker.
    fn source_marker(&self, package: &str) -> String {
        format!("nsp6-src-{package}-{}", self.token)
    }

    /// `package`'s build-output marker (in `target/out.txt` and every cache
    /// derived from it).
    fn output_marker(&self, package: &str) -> String {
        self.source_marker(package).to_uppercase()
    }
}

/// The workspace: project `mono` holding the monorepo `mono`.
fn workspace(log: &mut TestLog) -> Ws {
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let (mountpoint, _client) = zfs_test_environment(log);
    let fixture = WorkspaceFixture::builder()
        .member(REPOSITORY)
        .project(REPOSITORY, &[REPOSITORY])
        .build()
        .expect("fixture");
    let token = format!(
        "{}x{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    );
    let mut files: Vec<(String, String)> = vec![
        (".gitignore".into(), "target/\n".into()),
        (
            "Manifest.toml".into(),
            "members = [\"packages/*\"]\n".into(),
        ),
        ("libs/core/core.rs".into(), CORE_RS.into()),
    ];
    for package in PACKAGES {
        files.push((format!("packages/{package}/build.sh"), BUILD_SH.into()));
        files.push((
            format!("packages/{package}/src/main.rs"),
            main_rs(&format!("nsp6-src-{package}-{token}")),
        ));
    }
    let borrowed: Vec<(&str, &str)> =
        files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    fixture.commit_and_push(REPOSITORY, &borrowed, "monorepo").expect("commit");
    // The membership, with each package's build input.
    let mut membership = fixture.membership_toml().expect("membership");
    membership.push_str(&format!("[repositories.{REPOSITORY}.path-inputs]\n"));
    for package in PACKAGES {
        membership.push_str(&format!("\"packages/{package}\" = [\"libs/core\"]\n"));
    }
    fixture
        .commit_files(
            &fixture.root,
            &[(MEMBERSHIP, membership.as_str())],
            "membership",
        )
        .expect("membership");
    fixture
        .git(&fixture.root, &["push", "--quiet", "origin", "HEAD:main"])
        .expect("push");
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
        tenant: format!("org-nsp6-{}", std::process::id()),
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
    preparer_over(ws, mode, |backend| Box::new(backend))
}

/// The production preparer over the shipped backend of `mode`, reached
/// through `wrap`.
fn preparer_over(
    ws: &Ws,
    mode: CacheMode,
    wrap: impl FnOnce(StoreBackend) -> Box<dyn CacheBackend>,
) -> Preparer {
    let state = PreparationState::open(ws.state_dir()).expect("state");
    let backend = wrap(shipped_backend(&state, mode).expect("backend"));
    let provider = subset_operations();
    let views = ah_session_subset::SessionSubsetStore::new(state.subsets_dir(), Some(provider))
        .expect("views");
    Preparer::new(
        state,
        materializer(&ws.dirs),
        backend,
        views,
        ws.tenant.clone(),
    )
}

fn definition(ws: &Ws, mode: CacheMode) -> StartingPointDefinition {
    let table = json!({
        "source": { "workspace": WORKSPACE, "subset": REPOSITORY },
        "recipe": {
            "commands": [["sh", "-c", RECIPE]],
            "environment": { "NSP6_BUILD_LOG": ws.build_log().display().to_string() },
        },
        "cache": { "mode": mode.as_str() },
    });
    parse_definition(
        REPOSITORY,
        &table,
        &BTreeSet::from(["plain-git".to_string()]),
    )
    .unwrap_or_else(|refusals| panic!("definition: {refusals:?}"))
}

fn key() -> UpdaterKey {
    UpdaterKey::new(WORKSPACE, REPOSITORY, ENVIRONMENT, TRACKED_REFERENCE).expect("key")
}

/// Prepare the starting point `mono` with the backend of `mode`.
async fn prepare(ws: &Ws, preparer: &Preparer, mode: CacheMode) -> Publication {
    let definition = definition(ws, mode);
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

/// The record of a session over the whole of `mono` focused on `packages`.
fn focused_record(publication: &Publication, packages: &[&str]) -> ContractContraction {
    let paths = PathSelection {
        repository: REPOSITORY.to_string(),
        prefixes: packages.iter().map(|p| format!("packages/{p}")).collect(),
    };
    plan_path_contraction(publication, &[REPOSITORY.to_string()], Some(&paths), None)
        .expect("focused contraction")
}

/// Start a session of `mono` under `contraction` at `placement`.
async fn try_start(
    preparer: &Preparer,
    contraction: &ContractContraction,
    session: &str,
    placement: ExecutorPlacement,
) -> Result<PreparedSession, PrepareError> {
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
}

async fn start(
    preparer: &Preparer,
    contraction: &ContractContraction,
    session: &str,
    placement: ExecutorPlacement,
) -> PreparedSession {
    try_start(preparer, contraction, session, placement)
        .await
        .unwrap_or_else(|error| panic!("start session {session}: {error}"))
}

/// The packages built so far (the build log's first words).
fn builds(ws: &Ws) -> Vec<String> {
    std::fs::read_to_string(ws.build_log())
        .unwrap_or_default()
        .lines()
        .map(|line| line.split(' ').next().unwrap_or(line).to_string())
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
// Commands inside the session sandbox
// ---------------------------------------------------------------------------

/// Run `script` in the session's sandbox (the view's hidden paths hidden,
/// `/` readable, the session root writable); its exit status and output.
async fn run_in_session(view: &PublishedSessionSubset, script: &str) -> (bool, String) {
    let path = std::env::var("PATH").unwrap_or_default();
    let command = sandbox_core::SessionCommand::new(["sh", "-c", script])
        .current_dir(view.session_root())
        .env("PATH", path)
        .env("HOME", view.session_root().to_string_lossy())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // The compiler's temporary files stay in the writable session root.
        .env("TMPDIR", view.session_root().to_string_lossy());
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
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.success(), text)
}

/// Run `script` in the session's sandbox; it must succeed.
async fn in_session(view: &PublishedSessionSubset, script: &str) -> String {
    let (success, output) = run_in_session(view, script).await;
    assert!(success, "the session command failed: {script}\n{output}");
    output
}

/// The packages whose output marker the session can read anywhere under
/// its root (its working tree and its cache store), scanned inside the
/// session sandbox.
async fn output_markers_in_view(ws: &Ws, session: &PreparedSession) -> BTreeSet<String> {
    let mut script = String::new();
    for package in PACKAGES {
        script.push_str(&format!(
            "if grep -rqaF -e '{}' . 2>/dev/null; then echo 'HIT:{package}'; fi\n",
            ws.output_marker(package)
        ));
    }
    in_session(&session.view, &script)
        .await
        .lines()
        .filter_map(|line| line.strip_prefix("HIT:"))
        .map(str::to_string)
        .collect()
}

/// The packages present in the session's working tree of `mono`.
fn packages_in_view(session: &PreparedSession) -> BTreeSet<String> {
    let dir = session.view.session_root().join(REPOSITORY).join("packages");
    std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// `ah_cache_algebra`'s digest of every file of `dir` (names, contents,
/// modes): what "checksum-identical" compares.
fn tree_checksum(dir: &Path) -> String {
    ah_cache_algebra::digest::tree_digest(dir).expect("tree digest")
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

// ---------------------------------------------------------------------------
// The view over one package's prefix
// ---------------------------------------------------------------------------

/// A focused view of `packages` must be a coherent sparse tree holding only
/// them (and `libs/core`), and each of them must build and pass its test in
/// the session.
async fn assert_focused_view_builds(
    session: &PreparedSession,
    packages: &[&str],
    log: &mut TestLog,
) {
    assert_eq!(
        session.view.selection_isolation(),
        SelectionIsolation::Focus
    );
    let focus = session.contraction.focus.as_ref().expect("the record's focus");
    assert_eq!(focus.isolation, "focus-only");
    let mut directories = vec!["libs/core".to_string()];
    directories.extend(packages.iter().map(|p| format!("packages/{p}")));
    assert_eq!(
        session.view.record().focus,
        Some(ViewPathFocus {
            repository: REPOSITORY.to_string(),
            directories,
        }),
        "the view holds the prefixes and the build input the plan reported"
    );
    // Git reports a clean tree: nothing deleted, nothing modified, nothing
    // untracked outside `target/`.
    let status = in_session(
        &session.view,
        &format!("git -C {REPOSITORY} status --porcelain=v1"),
    )
    .await;
    assert_eq!(status.trim(), "", "git status in the view");
    let sparse = in_session(
        &session.view,
        &format!("git -C {REPOSITORY} ls-files -t | grep -c '^S ' || true"),
    )
    .await;
    assert!(
        sparse.trim().parse::<u32>().unwrap_or(0) > 0,
        "the excluded files are skip-worktree entries, not deletions: {sparse}"
    );
    // The excluded packages' files are absent from the working tree.
    assert_eq!(packages_in_view(session), set(packages));
    let root = session.view.session_root().join(REPOSITORY);
    assert!(
        root.join("libs/core/core.rs").is_file(),
        "the build input is present"
    );
    assert!(
        root.join("Manifest.toml").is_file(),
        "the root's files are present"
    );
    // Vacuity guard: each selected package compiles and runs its test.
    for package in packages {
        let output = in_session(&session.view, &test_script(package)).await;
        log.line(format!(
            "{package} in {}: {output}",
            session.view.session_root().display()
        ));
        assert!(
            output.contains("test result: ok. 1 passed"),
            "{package} builds and passes its test:\n{output}"
        );
    }
    let status = in_session(
        &session.view,
        &format!("git -C {REPOSITORY} status --porcelain=v1"),
    )
    .await;
    assert_eq!(status.trim(), "", "git status after the build");
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp6_path_subset_view_is_coherent_and_builds() {
    let mut log = TestLog::new("e2e_nsp6_path_subset_view_is_coherent_and_builds");
    let ws = workspace(&mut log);
    let preparer = preparer(&ws, CacheMode::Composable);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(&ws, &preparer, CacheMode::Composable).await;
    log.line(format!("publication: {publication:?}"));
    let baseline = preparer.views().baseline(&publication.baseline_id).expect("baseline");
    let before = tree_checksum(&baseline.root);
    for package in PACKAGES {
        assert!(
            baseline
                .root
                .join(REPOSITORY)
                .join("packages")
                .join(package)
                .join("target/out.txt")
                .is_file(),
            "the baseline is built: {package}"
        );
    }

    // A view over one package's prefix.
    let record = focused_record(&publication, &["alpha"]);
    log.line(format!("record: {record:?}"));
    assert!(record.removed_repositories.is_empty());
    let one = start(&preparer, &record, "nsp6-one", ExecutorPlacement::Developer).await;
    assert_eq!(one.view.record().parked, Vec::<String>::new());
    assert_focused_view_builds(&one, &["alpha"], &mut log).await;
    preparer.end_session(&key(), &one).expect("end");

    // Negative control: a view over two packages builds both.
    let record = focused_record(&publication, &["alpha", "beta"]);
    let two = start(&preparer, &record, "nsp6-two", ExecutorPlacement::Developer).await;
    assert_focused_view_builds(&two, &["alpha", "beta"], &mut log).await;
    preparer.end_session(&key(), &two).expect("end");

    // The baseline is checksum-identical afterwards.
    assert_eq!(
        tree_checksum(&baseline.root),
        before,
        "the baseline is unchanged"
    );
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// Enforced isolation of part of a repository
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp6_enforced_on_part_of_a_repository_is_refused() {
    let mut log = TestLog::new("e2e_nsp6_enforced_on_part_of_a_repository_is_refused");
    let ws = workspace(&mut log);
    let preparer = preparer(&ws, CacheMode::Composable);
    let _release = ReleaseOnPanic(&preparer);
    let publication = prepare(&ws, &preparer, CacheMode::Composable).await;
    let baselines = || -> Vec<String> {
        preparer.views().baselines().unwrap().into_iter().map(|b| b.id).collect()
    };
    let baselines_before = baselines();
    let records_before = std::fs::read_dir(ws.state_dir().join("artifacts")).unwrap().count();

    // A hosted session (which needs `enforced`) over a path subset: refused
    // before preparation, naming the object-store limit.
    let record = focused_record(&publication, &["alpha"]);
    let error = try_start(&preparer, &record, "nsp6-hosted", ExecutorPlacement::Hosted)
        .await
        .expect_err("a hosted path subset is refused");
    let message = error.to_string();
    log.line(format!("refusal: {message}"));
    assert!(message.contains("NSP-AREQ11"), "{message}");
    assert!(message.contains("object store"), "{message}");
    assert!(message.contains("enforced"), "{message}");
    // Nothing was prepared: no instance, no clone, no new baseline or record.
    assert!(preparer.views().instances().unwrap().is_empty());
    assert!(
        zfs_objects_of(preparer.views())
            .iter()
            .all(|object| !object.starts_with("ah_branch_")),
        "no instance branch"
    );
    assert_eq!(baselines(), baselines_before);
    assert_eq!(
        std::fs::read_dir(ws.state_dir().join("artifacts")).unwrap().count(),
        records_before
    );

    // The session-subset store refuses it on its own as well, before it
    // records an instance.
    let refused = preparer.views().prepare(&SessionSubsetRequest {
        session_id: "nsp6-hosted-view".to_string(),
        baseline_id: publication.baseline_id.clone(),
        selection: vec![REPOSITORY.to_string()],
        placement: ExecutorPlacement::Hosted,
        backend: SandboxKind::Local,
        host_os: "linux".to_string(),
        fallback: None,
        focus: Some(ViewPathFocus {
            repository: REPOSITORY.to_string(),
            directories: vec!["packages/alpha".to_string()],
        }),
        cache: None,
    });
    assert!(
        matches!(
            refused,
            Err(SessionSubsetError::EnforcedPathIsolation { .. })
        ),
        "{refused:?}"
    );
    assert!(preparer.views().instances().unwrap().is_empty());

    // An admission rule requiring enforced isolation of the subset is
    // refused at sealing.
    let mut enforced = record.clone();
    enforced.focus.as_mut().unwrap().isolation = "enforced".to_string();
    let sealed = seal(
        &resolve_contract(&LaunchSettings::default()),
        &SealInputs {
            contraction: Some(Box::new(enforced)),
            policy_revision: policy_revision([]),
            ..SealInputs::default()
        },
    );
    let diagnostics = sealed.expect_err("an enforced path focus is not sealed");
    assert!(
        diagnostics.iter().any(|d| d.message.contains("NSP-AREQ11")),
        "{diagnostics:?}"
    );

    // Negative control: the same session over whole repositories is admitted
    // and reports `enforced`.
    let whole = plan_contraction(&publication, &[REPOSITORY.to_string()], None).expect("whole");
    assert!(whole.is_empty());
    let sealed = seal(
        &resolve_contract(&LaunchSettings::default()),
        &SealInputs {
            contraction: Some(Box::new(whole.clone())),
            policy_revision: policy_revision([]),
            ..SealInputs::default()
        },
    );
    assert!(sealed.is_ok(), "{sealed:?}");
    let session = start(
        &preparer,
        &whole,
        "nsp6-hosted-whole",
        ExecutorPlacement::Hosted,
    )
    .await;
    assert_eq!(
        session.view.selection_isolation(),
        SelectionIsolation::Enforced
    );
    assert_eq!(session.cache_path, CachePath::Unchanged);
    assert_eq!(session.view.record().focus, None);
    preparer.end_session(&key(), &session).expect("end");
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// Caches follow the prefixes
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp6_caches_follow_the_prefixes() {
    let mut log = TestLog::new("e2e_nsp6_caches_follow_the_prefixes");
    let ws = workspace(&mut log);

    // The composable backend.
    let preparer_c = preparer(&ws, CacheMode::Composable);
    let release_c = ReleaseOnPanic(&preparer_c);
    let publication = prepare(&ws, &preparer_c, CacheMode::Composable).await;
    // Vacuity guard: the full-repository view holds every package's output.
    let whole = plan_contraction(&publication, &[REPOSITORY.to_string()], None).expect("whole");
    let full = start(
        &preparer_c,
        &whole,
        "nsp6-full",
        ExecutorPlacement::Developer,
    )
    .await;
    assert_eq!(full.cache_path, CachePath::Unchanged);
    assert_eq!(output_markers_in_view(&ws, &full).await, set(&PACKAGES));
    preparer_c.end_session(&key(), &full).expect("end");

    let record = focused_record(&publication, &["alpha"]);
    let session = start(&preparer_c, &record, "nsp6-c", ExecutorPlacement::Developer).await;
    log.line(format!(
        "composable: {:?} {:?}",
        session.cache_path, session.artifact
    ));
    assert_eq!(session.cache_path, CachePath::Contracted);
    assert_ne!(
        session.artifact.identity, publication.artifact,
        "the artifact was cut"
    );
    assert_eq!(
        session.artifact.members.keys().collect::<Vec<_>>(),
        [REPOSITORY],
        "the repository is kept, in part"
    );
    assert_eq!(
        output_markers_in_view(&ws, &session).await,
        set(&["alpha"]),
        "the view and its cache store hold only alpha's artifacts"
    );
    let cache_only = in_session(
        &session.view,
        &format!(
            "for m in {} {} {}; do if grep -rqaF -e \"$m\" .ah-cache; then echo \"HIT:$m\"; fi; done",
            ws.output_marker("alpha"),
            ws.output_marker("beta"),
            ws.output_marker("gamma")
        ),
    )
    .await;
    assert_eq!(
        cache_only.lines().filter(|l| l.starts_with("HIT:")).collect::<Vec<_>>(),
        [format!("HIT:{}", ws.output_marker("alpha"))],
        "the session's cache store holds only alpha's artifact"
    );
    preparer_c.end_session(&key(), &session).expect("end");
    teardown(&preparer_c, &mut log);
    drop(release_c);

    // The whole-workspace backend rebuilds over the prefix.
    let preparer_w = preparer(&ws, CacheMode::WholeWorkspace);
    let _release_w = ReleaseOnPanic(&preparer_w);
    let publication = prepare(&ws, &preparer_w, CacheMode::WholeWorkspace).await;
    let built_before = builds(&ws);
    let record = focused_record(&publication, &["alpha"]);
    assert_eq!(record.rebuilt_artifacts, vec![publication.artifact.clone()]);
    let session = start(&preparer_w, &record, "nsp6-w", ExecutorPlacement::Developer).await;
    log.line(format!(
        "whole-workspace: {:?} {:?}",
        session.cache_path, session.artifact
    ));
    assert!(
        matches!(&session.cache_path, CachePath::Rebuilt { reason } if reason.contains("whole-workspace")),
        "{:?}",
        session.cache_path
    );
    assert_ne!(session.artifact.identity, publication.artifact);
    assert_ne!(session.baseline_id, publication.baseline_id);
    let rebuilt: Vec<String> = builds(&ws)[built_before.len()..].to_vec();
    assert!(!rebuilt.is_empty(), "the subset was rebuilt");
    assert!(
        rebuilt.iter().all(|package| package == "alpha"),
        "only alpha was rebuilt over the prefix: {rebuilt:?}"
    );
    assert_eq!(
        output_markers_in_view(&ws, &session).await,
        set(&["alpha"]),
        "the rebuilt view and its cache store hold only alpha's artifacts"
    );
    assert_eq!(packages_in_view(&session), set(&["alpha"]));
    let status = in_session(
        &session.view,
        &format!("git -C {REPOSITORY} status --porcelain=v1"),
    )
    .await;
    assert_eq!(status.trim(), "", "git status in the rebuilt view");
    preparer_w.end_session(&key(), &session).expect("end");
    teardown(&preparer_w, &mut log);
    // Keep the mount point used (the dataset holds the state).
    assert!(ws.mountpoint.is_dir());
}

// ---------------------------------------------------------------------------
// A path subset of a revision-1 backend's artifact takes the rebuild path
// ---------------------------------------------------------------------------

/// Every request a backend received, in order.
type Requests = Arc<Mutex<Vec<serde_json::Value>>>;

/// The shipped backend through the wire form, reporting the schema revision
/// `revision` holds and answering as a backend of it does: a revision below
/// [`CONTRACT_PATHS_SCHEMA_VERSION`] does not know `contract`'s `paths` and
/// refuses it as an unknown parameter. Every request is recorded (see the
/// file's `allowed_mocks`).
struct OlderRevision {
    inner: InProcessTransport<StoreBackend>,
    revision: Arc<AtomicU32>,
    requests: Requests,
}

impl Transport for OlderRevision {
    fn exchange(&self, request: &serde_json::Value) -> Result<serde_json::Value, String> {
        self.requests.lock().unwrap().push(request.clone());
        let revision = self.revision.load(Ordering::SeqCst);
        let operation = request["operation"].as_str().unwrap_or_default();
        if revision < CONTRACT_PATHS_SCHEMA_VERSION
            && operation == "contract"
            && request["params"].get("paths").is_some()
        {
            return Ok(json!({
                "protocol_version": ah_cache_algebra::protocol::PROTOCOL_VERSION,
                "operation": operation,
                "error": { "code": "invalid-request", "message": "unknown field `paths`" },
            }));
        }
        let mut response = self.inner.exchange(request)?;
        if operation == "describe" {
            if let Some(reported) = response.pointer_mut("/result/schema_version") {
                *reported = json!(revision);
            }
        }
        Ok(response)
    }
}

/// The `contract` requests of `requests` that carry `paths`.
fn contracts_with_paths(requests: &Requests) -> Vec<serde_json::Value> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r["operation"] == "contract" && r["params"].get("paths").is_some())
        .cloned()
        .collect()
}

/// The operations of `requests`, in order.
fn operations(requests: &Requests) -> Vec<String> {
    requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r["operation"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp6_focus_on_a_revision_1_backend_takes_the_rebuild_path() {
    let mut log = TestLog::new("e2e_nsp6_focus_on_a_revision_1_backend_takes_the_rebuild_path");
    let ws = workspace(&mut log);
    let revision = Arc::new(AtomicU32::new(1));
    let requests: Requests = Arc::default();
    let mut name = String::new();
    let preparer = preparer_over(&ws, CacheMode::Composable, |backend| {
        name = backend.describe().expect("describe").name;
        Box::new(WireBackend::new(OlderRevision {
            inner: InProcessTransport::new(backend),
            revision: revision.clone(),
            requests: requests.clone(),
        }))
    });
    let _release = ReleaseOnPanic(&preparer);
    assert_eq!(
        preparer.backend().describe().expect("describe").schema_version,
        1,
        "the backend reports revision 1"
    );
    let publication = prepare(&ws, &preparer, CacheMode::Composable).await;
    log.line(format!("publication: {publication:?}"));
    let record = focused_record(&publication, &["alpha"]);
    log.line(format!("record: {record:?}"));
    assert!(record.removed_repositories.is_empty());

    // Revision 1: the focused session takes the rebuild path, naming the
    // backend and the revision, and the backend is never sent `paths`.
    requests.lock().unwrap().clear();
    let built_before = builds(&ws);
    let session = start(&preparer, &record, "nsp6-r1", ExecutorPlacement::Developer).await;
    log.line(format!(
        "revision 1: {:?} {:?}; requests {:?}",
        session.cache_path,
        session.artifact,
        operations(&requests)
    ));
    let expected = format!("the backend {name} reports cache-backend schema version 1");
    assert!(
        matches!(&session.cache_path, CachePath::Rebuilt { reason } if reason.contains(&expected)),
        "expected the rebuild path naming {expected:?}: {:?}",
        session.cache_path
    );
    assert_eq!(
        contracts_with_paths(&requests),
        Vec::<serde_json::Value>::new(),
        "a revision-1 backend is never sent `paths`"
    );
    // Vacuity guard: the session did reach the backend (it asked its
    // revision and produced the subset's artifact through it).
    let ops = operations(&requests);
    assert!(ops.iter().any(|op| op == "describe"), "{ops:?}");
    assert!(ops.iter().any(|op| op == "produce"), "{ops:?}");
    assert_ne!(session.artifact.identity, publication.artifact);
    assert_ne!(session.baseline_id, publication.baseline_id);
    let rebuilt: Vec<String> = builds(&ws)[built_before.len()..].to_vec();
    assert!(!rebuilt.is_empty(), "the subset was rebuilt");
    assert!(
        rebuilt.iter().all(|package| package == "alpha"),
        "only alpha was rebuilt over the prefix: {rebuilt:?}"
    );
    assert_eq!(packages_in_view(&session), set(&["alpha"]));
    assert_eq!(
        output_markers_in_view(&ws, &session).await,
        set(&["alpha"]),
        "the rebuilt view and its cache store hold only alpha's artifacts"
    );
    preparer.end_session(&key(), &session).expect("end");

    // Negative control: the same publication and session with the backend
    // reporting revision 2 contracts in place, sending `paths`.
    revision.store(2, Ordering::SeqCst);
    requests.lock().unwrap().clear();
    let built_before = builds(&ws);
    let session = start(&preparer, &record, "nsp6-r2", ExecutorPlacement::Developer).await;
    log.line(format!(
        "revision 2: {:?} {:?}; requests {:?}",
        session.cache_path,
        session.artifact,
        operations(&requests)
    ));
    assert_eq!(session.cache_path, CachePath::Contracted);
    assert_eq!(session.baseline_id, publication.baseline_id);
    assert_ne!(session.artifact.identity, publication.artifact);
    let sent = contracts_with_paths(&requests);
    assert_eq!(sent.len(), 1, "one contract with paths: {sent:?}");
    assert_eq!(sent[0]["params"]["paths"]["repository"], REPOSITORY);
    assert_eq!(builds(&ws), built_before, "nothing was rebuilt");
    assert_eq!(
        output_markers_in_view(&ws, &session).await,
        set(&["alpha"]),
        "the contracted view and its cache store hold only alpha's artifacts"
    );
    preparer.end_session(&key(), &session).expect("end");
    teardown(&preparer, &mut log);
}
