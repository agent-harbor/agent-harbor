// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP3 end-to-end: preparing a named starting point and keeping it current
//! (`specs/Named-Starting-Points.md` § "Preparation").
//!
//! Everything is real: a multi-repository Git workspace with local bare
//! `file://` remotes (`ah_repo::test_helpers::multi_repo`), this crate's
//! plain Git materializer executable driven through the production preparer
//! (`plan` in the Linux session sandbox), the shipped cache backends over
//! stores on disk, WA3's baselines captured as ZFS snapshots through this
//! checkout's snapshots daemon on the ZFS test dataset
//! (`specs/Test-Filesystem.md` § "Real-ZFS tests stay on the test dataset"),
//! session subsets cloned from them, and a session's first command run in the
//! Linux session sandbox. Every test fails, naming the remedy, when the ZFS
//! test dataset or the daemon is missing; none skips.
//!
//! The recipe is a shell loop over each repository's `build.sh`, which
//! rebuilds `target/out.txt` only when it is missing or older than its source
//! and appends one line per real build to a log outside the workspace
//! (`<repository> <marker> <directory>`), so a test tells a production by the
//! backend (built under `backends/`) from the baseline's build (under
//! `roots/`) and a reuse from a rebuild.
//!
//! # Mocks
//!
//! `allowed_mocks`: the abort points of `e2e_nsp3_crash_at_the_new_stages`
//! are test-only hooks that inject process death at deterministic stages,
//! which a real crash cannot reach reproducibly. WA3's
//! `e2e_wa3_crash_before_publish_discards_instance` covers its own stages;
//! this covers only the stages NSP3 adds. The race test holds its first build
//! open with the recipe itself (a real build script waiting on a file), not
//! with a hook in the preparer. Nothing else is replaced.
//!
//! The session sandbox and the ZFS daemon are Linux-only, so the file is too.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cache_algebra::protocol::CacheMode;
use ah_cache_algebra::reference::Store;
use ah_domain_types::sandbox::SandboxKind;
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_named_starting_points::prepare::{TRACKED_REFERENCE, shipped_backend};
use ah_named_starting_points::{
    GitLsRemote, PreparationOutcome, PreparationRequest, PreparationState, Preparer, Publication,
    StartingPointDefinition, UpdaterKey, WhenBusy, parse_definition,
};
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::protocol::{PROTOCOL_VERSION, ResolutionSnapshot, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use ah_rest_server::subset_operations::AhSubsetOperations;
use ah_session_subset::abort_points::{ABORT_AT_ENV, PREPARATION_STAGES};
use ah_session_subset::{
    ExecutorPlacement, SessionSubsetRequest, SessionSubsetStore, SubsetOperations,
};
use serde_json::{Value, json};

const MEMBERSHIP: &str = ".agents/projects.toml";
const WORKSPACE: &str = "ws_01JC0000000000000000000000";
const ENVIRONMENT: &str = "linux-local";
/// Names the JSON of a crash helper's job (see [`nsp3_crash_helper`]).
const CRASH_HELPER_ENV: &str = "NSP3_CRASH_HELPER";
/// `SIGABRT`, which an abort point raises.
const SIGABRT: i32 = 6;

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
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("nsp3");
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

/// The ZFS test dataset (`AH_ZFS_TEST_DATASET`, else the one `just
/// create-test-filesystems` creates).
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

/// The ZFS datasets and snapshots whose name contains `needle`.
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

/// Each repository's build: rebuilds `target/out.txt` from `src.txt` only
/// when needed, and logs each real build to `$NSP3_BUILD_LOG`. With
/// `$NSP3_HOLD/enabled` present, the first build to create `$NSP3_HOLD/held`
/// waits for `$NSP3_HOLD/release`.
const BUILD_SH: &str = r#"#!/bin/sh
set -e
if [ -n "$NSP3_HOLD" ] && [ -e "$NSP3_HOLD/enabled" ] && mkdir "$NSP3_HOLD/held" 2>/dev/null; then
  while [ ! -e "$NSP3_HOLD/release" ]; do sleep 0.05; done
fi
if [ -f target/out.txt ] && [ target/out.txt -nt src.txt ]; then
  echo up-to-date
else
  mkdir -p target
  cat src.txt > target/out.txt
  echo built >> target/builds.log
  echo "$(basename "$PWD") $(head -n 1 src.txt) $PWD" >> "$NSP3_BUILD_LOG"
fi
"#;

/// The recipe: build every repository at the workspace root.
fn recipe_command() -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        "for d in */; do (cd \"$d\" && sh build.sh); done".into(),
    ]
}

fn marker(repo: &str, version: u32) -> String {
    format!("NSP3-MARKER-{repo}-v{version}")
}

struct Ws {
    fixture: WorkspaceFixture,
    /// On the ZFS test dataset: the preparation state.
    zfs: tempfile::TempDir,
    /// Outside ZFS: the materializer preparer's cache and state, the build
    /// log and the hold directory.
    work: tempfile::TempDir,
    dirs: PreparerDirs,
    tenant: String,
}

impl Ws {
    fn state_dir(&self) -> PathBuf {
        self.zfs.path().join("state")
    }

    fn build_log(&self) -> PathBuf {
        self.work.path().join("builds.log")
    }

    fn hold(&self) -> PathBuf {
        self.work.path().join("hold")
    }

    fn source(&self) -> SourceSpec {
        SourceSpec {
            repository: self.fixture.root.display().to_string(),
            revision: "HEAD".to_string(),
        }
    }
}

/// A workspace of `members` (project `projects`, `depends`), each holding
/// `build.sh` and its version-1 marker in `src.txt`, on `main`.
fn workspace(
    log: &mut TestLog,
    members: &[&str],
    projects: &[(&str, &[&str])],
    depends: &[(&str, &str)],
) -> Ws {
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let (mountpoint, _client) = zfs_test_environment(log);
    let mut builder = WorkspaceFixture::builder();
    for member in members {
        builder = builder.member(*member);
    }
    for (project, repos) in projects {
        builder = builder.project(*project, repos);
    }
    for (member, dependency) in depends {
        builder = builder.depends_on(*member, *dependency);
    }
    let fixture = builder.build().expect("fixture");
    for member in members {
        fixture
            .commit_and_push(
                member,
                &[
                    ("build.sh", BUILD_SH),
                    ("src.txt", &format!("{}\n", marker(member, 1))),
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
        "fixture {}, state {}, work {}",
        fixture.base.display(),
        zfs.path().display(),
        work.path().display()
    ));
    Ws {
        fixture,
        zfs,
        work,
        dirs,
        tenant: format!("org-nsp3-{}", std::process::id()),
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
/// session sandbox, fetches unconfined (as the interactive CLI runs them;
/// their confinement is WA5's test).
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

/// A preparer over `ws`'s state with the shipped backend of `mode` and the
/// ZFS provider.
fn preparer(ws: &Ws, mode: CacheMode) -> Preparer {
    let state = PreparationState::open(ws.state_dir()).expect("state");
    let backend = shipped_backend(&state, mode).expect("backend");
    let provider = subset_operations();
    let views = SessionSubsetStore::new(state.subsets_dir(), Some(provider)).expect("views");
    Preparer::new(
        state,
        materializer(&ws.dirs),
        Box::new(backend),
        views,
        ws.tenant.clone(),
    )
}

/// The definition `name` over `source`, with the recipe and `cache`.
fn definition(ws: &Ws, name: &str, source: Value, cache: &str) -> StartingPointDefinition {
    let table = json!({
        "source": source,
        "recipe": {
            "commands": [recipe_command()],
            "environment": {
                "NSP3_BUILD_LOG": ws.build_log().display().to_string(),
                "NSP3_HOLD": ws.hold().display().to_string(),
            },
        },
        "cache": { "mode": cache },
    });
    parse_definition(name, &table, &BTreeSet::from(["plain-git".to_string()]))
        .unwrap_or_else(|refusals| panic!("definition {name}: {refusals:?}"))
}

fn request<'a>(
    definition: &'a StartingPointDefinition,
    heads: &'a GitLsRemote,
) -> PreparationRequest<'a> {
    PreparationRequest {
        definition,
        trusted: true,
        origin_scope: "db-workspace",
        environment: ENVIRONMENT,
        reference: TRACKED_REFERENCE,
        heads,
    }
}

fn key(name: &str) -> UpdaterKey {
    UpdaterKey::new(WORKSPACE, name, ENVIRONMENT, TRACKED_REFERENCE).expect("key")
}

async fn snapshot(ws: &Ws) -> ResolutionSnapshot {
    materializer(&ws.dirs)
        .resolve(&ws.source())
        .await
        .expect("resolve the workspace")
}

fn head(ws: &Ws, member: &str) -> String {
    let path = ws.fixture.member(member).expect("member");
    ws.fixture.git(&path, &["rev-parse", "HEAD"]).expect("rev-parse")
}

/// Commit version `version` of `member`'s source and push it to `main` (its
/// tracked ref). Returns the commit.
fn move_member(ws: &Ws, member: &str, version: u32) -> String {
    ws.fixture
        .commit_and_push(
            member,
            &[("src.txt", &format!("{}\n", marker(member, version)))],
            &format!("{member} v{version}"),
        )
        .expect("move the tracked ref")
}

/// One logged build.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BuildLine {
    repository: String,
    marker: String,
    /// Built by the backend (`backends/`) rather than in a baseline root.
    by_backend: bool,
}

fn builds(ws: &Ws) -> Vec<BuildLine> {
    let text = std::fs::read_to_string(ws.build_log()).unwrap_or_default();
    text.lines()
        .map(|line| {
            let mut fields = line.splitn(3, ' ');
            let repository = fields.next().unwrap_or_default().to_string();
            let marker = fields.next().unwrap_or_default().to_string();
            let dir = fields.next().unwrap_or_default();
            let by_backend = dir.contains("/backends/");
            assert!(
                by_backend || dir.contains("/roots/"),
                "a build outside the backend and the baseline roots: {line}"
            );
            BuildLine {
                repository,
                marker,
                by_backend,
            }
        })
        .collect()
}

fn backend_builds_of(lines: &[BuildLine], marker: &str) -> usize {
    lines.iter().filter(|line| line.by_backend && line.marker == marker).count()
}

fn prepared(outcome: PreparationOutcome) -> Publication {
    match outcome {
        PreparationOutcome::Prepared(publication) => publication,
        other => panic!("expected a new publication: {other:?}"),
    }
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

/// On a failing test, end every instance and release every baseline of the
/// preparer's store, so a failure leaves no ZFS clone or snapshot behind on
/// the shared test dataset. (A passing test calls [`teardown`], which also
/// asserts it.)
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

/// Start a session from `publication`: a session subset cloned from its
/// baseline, then the session's first command in the session sandbox, which
/// prints every repository's built output. Returns the instance id and the
/// output.
async fn start_session(
    preparer: &Preparer,
    publication: &Publication,
    session: &str,
) -> (String, String) {
    let view = preparer
        .views()
        .prepare(&SessionSubsetRequest {
            session_id: session.to_string(),
            baseline_id: publication.baseline_id.clone(),
            selection: publication.closure.clone(),
            placement: ExecutorPlacement::Developer,
            backend: SandboxKind::Local,
            host_os: "linux".to_string(),
            fallback: None,
            focus: None,
            cache: None,
        })
        .expect("a session view of the published starting point");
    let path = std::env::var("PATH").unwrap_or_default();
    let command = sandbox_core::SessionCommand::new([
        "sh",
        "-c",
        "for d in */; do cat \"$d/target/out.txt\"; done",
    ])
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
        .expect("launch the session's first command");
    let output = child.wait_with_output().await.expect("wait for it");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.success(),
        "the session's first command failed: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (view.record().id.clone(), stdout)
}

/// Whether `name` is one of Reprobuild's executables (`repro`, `repro-*`,
/// `reprobuild*`).
fn is_reprobuild(name: &str) -> bool {
    name == "repro" || name.starts_with("repro-") || name.starts_with("reprobuild")
}

/// Whether directory `dir` holds a Reprobuild executable.
fn holds_reprobuild(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|entry| is_reprobuild(&entry.file_name().to_string_lossy()))
    })
}

/// Replace `PATH` with one that reaches every executable `PATH` held except
/// Reprobuild's. The host's NixOS profile holds Reprobuild beside Git, `zfs`,
/// `ip` and the shell, so such a directory is replaced by the package
/// directories its entries link to (all below `/nix/store`, which the session
/// sandbox can read, unlike a directory of links in the test's own tree).
/// Asserts that neither `repro` nor `reprobuild` is found afterwards, by the
/// lookup a shell does, while the tools the path needs still are.
fn without_reprobuild_on_path(log: &mut TestLog) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut left_out = BTreeSet::new();
    let push = |dir: PathBuf, dirs: &mut Vec<PathBuf>| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    for dir in std::env::split_paths(&path) {
        if !holds_reprobuild(&dir) {
            push(dir, &mut dirs);
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let target = std::fs::canonicalize(entry.path()).ok();
            let package_dir = target.as_deref().and_then(Path::parent).map(Path::to_path_buf);
            match package_dir {
                Some(package_dir)
                    if !is_reprobuild(&name)
                        && package_dir != dir
                        && !holds_reprobuild(&package_dir) =>
                {
                    push(package_dir, &mut dirs);
                }
                _ => {
                    left_out.insert(entry.path());
                }
            }
        }
    }
    assert!(
        left_out.iter().any(|p| p.file_name().is_some_and(|n| n == "repro")),
        "vacuity: this host's PATH held no `repro` to leave out: {left_out:?}"
    );
    let joined = std::env::join_paths(&dirs).expect("join PATH");
    // SAFETY: set before any thread that reads the environment starts.
    unsafe { std::env::set_var("PATH", &joined) };
    for program in ["repro", "reprobuild"] {
        let status = std::process::Command::new("sh")
            .args(["-c", &format!("command -v {program}")])
            .status()
            .expect("run sh");
        assert!(!status.success(), "`command -v {program}` found it");
    }
    for program in ["git", "zfs", "ip", "sh", "cat"] {
        let status = std::process::Command::new("sh")
            .args(["-c", &format!("command -v {program} >/dev/null")])
            .status()
            .expect("run sh");
        assert!(status.success(), "{program} must stay on PATH");
    }
    log.line(format!(
        "PATH without Reprobuild: {} directories; left out: {left_out:?}",
        dirs.len()
    ));
}

/// The mtime and inode of `path`.
fn stat(path: &Path) -> (std::time::SystemTime, u64) {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (meta.modified().unwrap(), meta.ino())
}

// ---------------------------------------------------------------------------
// e2e_nsp3_prepare_with_plain_git_and_no_reprobuild
// ---------------------------------------------------------------------------

/// Plain Git materializer, whole-workspace backend, no Reprobuild on `PATH`:
/// preparing publishes a baseline and an artifact record carrying the name,
/// members, revisions and backend identity, and a session starts from it.
/// An unchanged descriptor and backend are not rebuilt; a changed member
/// commit is.
/// @tag nsp3
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp3_prepare_with_plain_git_and_no_reprobuild() {
    let mut log = TestLog::new("e2e_nsp3_prepare_with_plain_git_and_no_reprobuild");
    without_reprobuild_on_path(&mut log);
    let ws = workspace(
        &mut log,
        &["app", "lib", "tool"],
        &[("web", &["app"]), ("tools", &["tool"])],
        &[("app", "lib")],
    );
    let web = definition(
        &ws,
        "web",
        json!({ "workspace": WORKSPACE, "repositories": ["app"] }),
        "whole-workspace",
    );
    let heads = GitLsRemote::default();
    let preparer = preparer(&ws, CacheMode::WholeWorkspace);
    let _release = ReleaseOnPanic(&preparer);

    // First preparation.
    let base = snapshot(&ws).await;
    let first = prepared(
        preparer
            .prepare(&request(&web, &heads), &base, WhenBusy::ServePrevious)
            .await
            .expect("prepare"),
    );
    log.line(format!("first: {first:?}"));
    assert_eq!(first.closure, vec!["app".to_string(), "lib".to_string()]);
    assert_eq!(first.backend.name, "ah-whole-workspace");
    assert_eq!(first.backend.mode, CacheMode::WholeWorkspace);
    assert!(first.member_artifacts.is_empty());

    // The baseline: a ZFS snapshot holding the built closure, nothing else.
    let baseline = preparer.views().baseline(&first.baseline_id).expect("baseline record");
    assert_eq!(baseline.provider.as_deref(), Some("zfs"));
    let first_native = baseline.snapshot_native.clone().expect("a ZFS snapshot");
    assert_eq!(
        zfs_names_containing(&first_native).len(),
        1,
        "the baseline is a ZFS snapshot"
    );
    assert!(baseline.root.starts_with(ws.zfs.path().canonicalize().unwrap()));
    for repo in ["app", "lib"] {
        let out = std::fs::read_to_string(baseline.root.join(repo).join("target/out.txt"))
            .expect("built output in the baseline");
        assert_eq!(out.trim(), marker(repo, 1));
    }
    assert!(
        !baseline.root.join("tool").exists(),
        "tool is outside the selection"
    );

    // The artifact record: name, members at their revisions, backend.
    let records = preparer.state().records().unwrap();
    let record = records.get(&first.artifact).unwrap().expect("artifact record");
    assert_eq!(record.starting_points, BTreeSet::from(["web".to_string()]));
    assert_eq!(record.backend, first.backend);
    let members: BTreeMap<String, String> = record
        .members
        .iter()
        .map(|(id, member)| (id.clone(), member.revision.clone()))
        .collect();
    assert_eq!(
        members,
        BTreeMap::from([
            ("app".to_string(), head(&ws, "app")),
            ("lib".to_string(), head(&ws, "lib")),
        ])
    );
    assert!(
        record.parents.is_empty(),
        "a whole-workspace artifact has no parents"
    );
    // The stamp is recorded.
    assert_eq!(
        preparer.state().stamps(&key("web")).load(WORKSPACE, "web").unwrap().as_ref(),
        Some(&first.stamp)
    );

    // Vacuity guard: the first preparation built (the backend once per
    // repository, the baseline once per repository).
    let after_first = builds(&ws);
    log.line(format!("builds after the first: {after_first:?}"));
    for repo in ["app", "lib"] {
        assert_eq!(
            backend_builds_of(&after_first, &marker(repo, 1)),
            1,
            "{repo}"
        );
    }
    assert_eq!(after_first.len(), 4, "{after_first:?}");
    let outputs = [
        stat(&baseline.root.join("app/target/out.txt")),
        stat(&baseline.root.join("lib/target/out.txt")),
    ];

    // A session starts from it.
    let (instance, printed) = start_session(&preparer, &first, "nsp3-plain-1").await;
    log.line(format!("session {instance} printed {printed:?}"));
    assert!(printed.contains(&marker("app", 1)) && printed.contains(&marker("lib", 1)));

    // Unchanged descriptor and backend: reused, nothing rebuilt.
    let again = snapshot(&ws).await;
    match preparer
        .prepare(&request(&web, &heads), &again, WhenBusy::ServePrevious)
        .await
        .expect("prepare again")
    {
        PreparationOutcome::Reused(publication) => assert_eq!(publication, first),
        other => panic!("an unchanged starting point is reused: {other:?}"),
    }
    assert_eq!(builds(&ws), after_first, "nothing was built");
    assert_eq!(
        [
            stat(&baseline.root.join("app/target/out.txt")),
            stat(&baseline.root.join("lib/target/out.txt")),
        ],
        outputs,
        "the build outputs are untouched"
    );

    // Negative control: one member's commit changes, and it is rebuilt.
    move_member(&ws, "lib", 2);
    let moved = snapshot(&ws).await;
    let second = prepared(
        preparer
            .prepare(&request(&web, &heads), &moved, WhenBusy::ServePrevious)
            .await
            .expect("prepare after the move"),
    );
    log.line(format!("second: {second:?}"));
    assert_ne!(second.artifact, first.artifact);
    assert_ne!(second.baseline_id, first.baseline_id);
    let after_second = builds(&ws);
    assert_eq!(backend_builds_of(&after_second, &marker("lib", 2)), 1);
    assert_eq!(
        backend_builds_of(&after_second, &marker("app", 1)),
        2,
        "a whole-workspace backend rebuilds the whole selection"
    );
    let second_record = records.get(&second.artifact).unwrap().expect("record");
    assert_eq!(second_record.members["lib"].revision, head(&ws, "lib"));
    // The previous baseline is kept while the session uses it.
    assert!(preparer.views().has_baseline(&first.baseline_id).unwrap());
    let first_root = baseline.root.clone();
    assert!(first_root.is_dir());

    // Once the session has ended, the next pass (nothing moved: reused)
    // retires it, with its root and its snapshot.
    preparer.views().end_session(&instance).unwrap();
    match preparer
        .prepare(&request(&web, &heads), &moved, WhenBusy::ServePrevious)
        .await
        .expect("prepare once more")
    {
        PreparationOutcome::Reused(publication) => assert_eq!(publication, second),
        other => panic!("nothing moved: {other:?}"),
    }
    assert!(!preparer.views().has_baseline(&first.baseline_id).unwrap());
    assert!(
        !first_root.exists(),
        "the retired baseline's root is removed"
    );
    assert!(zfs_names_containing(&first_native).is_empty());
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// e2e_nsp3_composable_backend_reuses_unchanged_member
// ---------------------------------------------------------------------------

/// With the composable reference backend and three members, moving one
/// member's tracked ref re-produces only that member and re-combines; the
/// other two artifacts are reused by identity.
/// @tag nsp3
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp3_composable_backend_reuses_unchanged_member() {
    let mut log = TestLog::new("e2e_nsp3_composable_backend_reuses_unchanged_member");
    let ws = workspace(
        &mut log,
        &["alpha", "beta", "gamma"],
        &[("trio", &["alpha", "beta", "gamma"])],
        &[],
    );
    let trio = definition(
        &ws,
        "trio",
        json!({ "workspace": WORKSPACE, "subset": "trio" }),
        "composable",
    );
    let heads = GitLsRemote::default();
    let preparer = preparer(&ws, CacheMode::Composable);
    let _release = ReleaseOnPanic(&preparer);

    let first = prepared(
        preparer
            .maintain(
                &request(&trio, &heads),
                &ws.source(),
                WhenBusy::ServePrevious,
            )
            .await
            .expect("first preparation"),
    );
    log.line(format!("first: {first:?}"));
    assert_eq!(first.backend.mode, CacheMode::Composable);
    assert_eq!(
        first.member_artifacts.keys().cloned().collect::<Vec<_>>(),
        vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()]
    );
    let distinct: BTreeSet<&String> = first.member_artifacts.values().collect();
    assert_eq!(distinct.len(), 3, "three distinct member artifacts");
    let after_first = builds(&ws);
    for repo in ["alpha", "beta", "gamma"] {
        assert_eq!(
            backend_builds_of(&after_first, &marker(repo, 1)),
            1,
            "{repo}"
        );
    }
    // The tracked refs are the members' `main`, at their heads.
    assert_eq!(
        first.stamp.tracked_heads.get("beta:main"),
        Some(&Some(head(&ws, "beta")))
    );

    // Move beta's tracked ref; the next maintenance pass picks it up.
    move_member(&ws, "beta", 2);
    let second = prepared(
        preparer
            .maintain(
                &request(&trio, &heads),
                &ws.source(),
                WhenBusy::ServePrevious,
            )
            .await
            .expect("maintenance after the move"),
    );
    log.line(format!("second: {second:?}"));
    let after_second = builds(&ws);
    log.line(format!("builds: {after_second:?}"));

    // Only beta was produced again.
    assert_eq!(backend_builds_of(&after_second, &marker("beta", 2)), 1);
    for repo in ["alpha", "gamma"] {
        assert_eq!(
            backend_builds_of(&after_second, &marker(repo, 1)),
            1,
            "{repo} was not produced again"
        );
        assert_eq!(
            second.member_artifacts[repo], first.member_artifacts[repo],
            "{repo}'s artifact is reused by identity"
        );
    }
    assert_ne!(
        second.member_artifacts["beta"],
        first.member_artifacts["beta"]
    );

    // Re-combined: a new combined artifact whose parents are the two reused
    // artifacts and beta's new one.
    assert_ne!(second.artifact, first.artifact);
    let records = preparer.state().records().unwrap();
    let combined = records.get(&second.artifact).unwrap().expect("combined record");
    let parents: BTreeSet<String> = combined.parents.iter().cloned().collect();
    let expected: BTreeSet<String> = second.member_artifacts.values().cloned().collect();
    assert_eq!(parents, expected);
    assert_eq!(combined.members["beta"].revision, head(&ws, "beta"));
    for identity in second.member_artifacts.values() {
        let leaf = records.get(identity).unwrap().expect("each member's artifact is recorded");
        assert!(leaf.starting_points.contains("trio"));
    }

    // A pass with nothing moved rebuilds nothing.
    match preparer
        .maintain(
            &request(&trio, &heads),
            &ws.source(),
            WhenBusy::ServePrevious,
        )
        .await
        .expect("idle pass")
    {
        PreparationOutcome::Reused(publication) => assert_eq!(publication, second),
        other => panic!("nothing moved: {other:?}"),
    }
    assert_eq!(builds(&ws), after_second);

    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// e2e_nsp3_tracked_ref_maintenance_single_updater
// ---------------------------------------------------------------------------

/// Two maintenance loops race to refresh the same (starting point,
/// environment, ref) while the first's build is held open: exactly one
/// builds, the other serves the previous valid artifact, and a session
/// launched meanwhile starts from it; it stays published until replaced.
/// @tag nsp3
#[test]
fn e2e_nsp3_tracked_ref_maintenance_single_updater() {
    let mut log = TestLog::new("e2e_nsp3_tracked_ref_maintenance_single_updater");
    let ws = workspace(
        &mut log,
        &["app", "lib"],
        &[("web", &["app"])],
        &[("app", "lib")],
    );
    let ws = Arc::new(ws);
    let web = Arc::new(definition(
        &ws,
        "web",
        json!({ "workspace": WORKSPACE, "repositories": ["app"] }),
        "whole-workspace",
    ));
    let heads = GitLsRemote::default();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let main_preparer = preparer(&ws, CacheMode::WholeWorkspace);
    let _release = ReleaseOnPanic(&main_preparer);
    let previous = prepared(
        runtime
            .block_on(main_preparer.maintain(
                &request(&web, &heads),
                &ws.source(),
                WhenBusy::ServePrevious,
            ))
            .expect("first preparation"),
    );
    log.line(format!("previous: {previous:?}"));

    // The tracked ref moves; the next build will be held open.
    move_member(&ws, "app", 2);
    std::fs::create_dir_all(ws.hold().join("enabled")).unwrap();
    // Whatever happens below, the held build is let go when the test ends,
    // so no build script is left waiting after a failure.
    let _let_go = LetGo(ws.hold().join("release"));

    // Loop A: its first build blocks in the recipe.
    let loop_a = {
        let ws = Arc::clone(&ws);
        let web = Arc::clone(&web);
        std::thread::spawn(move || {
            let preparer = preparer(&ws, CacheMode::WholeWorkspace);
            let heads = GitLsRemote::default();
            let runtime =
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(preparer.maintain(
                &request(&web, &heads),
                &ws.source(),
                WhenBusy::ServePrevious,
            ))
        })
    };
    let held = ws.hold().join("held");
    let deadline = Instant::now() + Duration::from_secs(180);
    while !held.exists() {
        assert!(Instant::now() < deadline, "loop A never reached its build");
        if loop_a.is_finished() {
            panic!("loop A ended before building: {:?}", loop_a.join());
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // Loop B races for the same key while A is held.
    let (sender, receiver) = std::sync::mpsc::channel();
    let loop_b = {
        let ws = Arc::clone(&ws);
        let web = Arc::clone(&web);
        std::thread::spawn(move || {
            let preparer = preparer(&ws, CacheMode::WholeWorkspace);
            let heads = GitLsRemote::default();
            let runtime =
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let outcome = runtime.block_on(preparer.maintain(
                &request(&web, &heads),
                &ws.source(),
                WhenBusy::ServePrevious,
            ));
            let _ = sender.send(outcome);
        })
    };
    let outcome_b = receiver.recv_timeout(Duration::from_secs(60));
    // Vacuity guard: A was held the whole time B attempted.
    assert!(held.exists() && !ws.hold().join("release").exists());
    assert!(
        !loop_a.is_finished(),
        "A must still be held while B attempts"
    );
    let outcome_b = outcome_b.expect("loop B must answer while A is held").expect("loop B");
    log.line(format!("loop B: {outcome_b:?}"));
    match &outcome_b {
        PreparationOutcome::InFlight { serving } => {
            assert_eq!(
                serving.as_ref(),
                Some(&previous),
                "B serves the previous artifact"
            );
        }
        other => panic!("only one updater may build; B {other:?}"),
    }

    // A task launched meanwhile starts from the previous valid artifact,
    // which is still the published one.
    let published = main_preparer.state().publication(&key("web")).unwrap();
    assert_eq!(published.as_ref(), Some(&previous));
    let (instance, printed) =
        runtime.block_on(start_session(&main_preparer, &previous, "nsp3-race-1"));
    log.line(format!("session meanwhile printed {printed:?}"));
    assert!(printed.contains(&marker("app", 1)), "{printed}");
    assert!(!printed.contains(&marker("app", 2)), "{printed}");

    // Release A; it publishes the replacement.
    std::fs::create_dir_all(ws.hold().join("release")).unwrap();
    let outcome_a = loop_a.join().expect("loop A").expect("loop A preparation");
    loop_b.join().expect("loop B thread");
    let replacement = prepared(outcome_a);
    log.line(format!("replacement: {replacement:?}"));
    assert_ne!(replacement.baseline_id, previous.baseline_id);
    assert_eq!(
        main_preparer.state().publication(&key("web")).unwrap().as_ref(),
        Some(&replacement)
    );
    // Exactly one build of the new commit.
    let lines = builds(&ws);
    log.line(format!("builds: {lines:?}"));
    assert_eq!(backend_builds_of(&lines, &marker("app", 2)), 1, "{lines:?}");
    assert_eq!(
        lines.iter().filter(|l| !l.by_backend && l.marker == marker("app", 2)).count(),
        1,
        "{lines:?}"
    );
    // The previous baseline outlives its replacement while the session uses it.
    assert!(main_preparer.views().has_baseline(&previous.baseline_id).unwrap());

    main_preparer.views().end_session(&instance).unwrap();
    teardown(&main_preparer, &mut log);
}

/// Creates the hold's `release` directory when dropped.
struct LetGo(PathBuf);

impl Drop for LetGo {
    fn drop(&mut self) {
        let _ = std::fs::create_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// e2e_nsp3_crash_at_the_new_stages
// ---------------------------------------------------------------------------

/// A crash helper's job, passed as JSON in [`CRASH_HELPER_ENV`].
#[derive(serde::Serialize, serde::Deserialize)]
struct CrashJob {
    state: PathBuf,
    cache_dir: PathBuf,
    materializer_state: PathBuf,
    fixture_root: PathBuf,
    build_log: PathBuf,
    hold: PathBuf,
    tenant: String,
    definition: Value,
}

/// Run by `e2e_nsp3_crash_at_the_new_stages` in a child process (this test
/// binary, this test only) with an abort point selected: one maintenance
/// pass, which dies at that stage. Without [`CRASH_HELPER_ENV`] it does
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn nsp3_crash_helper() {
    let Ok(job) = std::env::var(CRASH_HELPER_ENV) else {
        return;
    };
    let job: CrashJob = serde_json::from_str(&job).expect("job");
    let (_, _client) = zfs_test_environment(&mut TestLog::new("nsp3_crash_helper"));
    let state = PreparationState::open(&job.state).expect("state");
    let backend = shipped_backend(&state, CacheMode::WholeWorkspace).expect("backend");
    let provider = subset_operations();
    let views = SessionSubsetStore::new(state.subsets_dir(), Some(provider)).expect("views");
    let preparer = Preparer::new(
        state,
        materializer(&PreparerDirs {
            cache_dir: job.cache_dir.clone(),
            state_dir: job.materializer_state.clone(),
        }),
        Box::new(backend),
        views,
        job.tenant.clone(),
    );
    let definition = parse_definition(
        "web",
        &job.definition,
        &BTreeSet::from(["plain-git".to_string()]),
    )
    .expect("definition");
    let heads = GitLsRemote::default();
    let source = SourceSpec {
        repository: job.fixture_root.display().to_string(),
        revision: "HEAD".to_string(),
    };
    let outcome = preparer.maintain(&request(&definition, &heads), &source, WhenBusy::Wait).await;
    panic!("the helper must die at its abort point, but the pass ended: {outcome:?}");
}

/// Every artifact the backend store holds, and every artifact record.
fn store_and_records(preparer: &Preparer) -> (BTreeSet<String>, BTreeSet<String>) {
    let store = Store::open(preparer.state().backend_store(CacheMode::WholeWorkspace)).unwrap();
    let held: BTreeSet<String> = store.artifact_identities().unwrap().into_iter().collect();
    let dir = preparer.state().root().join("artifacts");
    let recorded: BTreeSet<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry.file_name().to_string_lossy().strip_suffix(".json").map(str::to_string)
        })
        .collect();
    (held, recorded)
}

/// Directories below `roots/` (materialized baselines and staging).
fn roots(preparer: &Preparer) -> BTreeSet<String> {
    std::fs::read_dir(preparer.state().roots_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// Preparation killed at each new abort point publishes no baseline from a
/// partial build, leaves no record pointing at missing content and, once
/// the next preparation completes, no content without an owning record.
/// @tag nsp3
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp3_crash_at_the_new_stages() {
    let mut log = TestLog::new("e2e_nsp3_crash_at_the_new_stages");
    let ws = workspace(
        &mut log,
        &["app", "lib"],
        &[("web", &["app"])],
        &[("app", "lib")],
    );
    let web = definition(
        &ws,
        "web",
        json!({ "workspace": WORKSPACE, "repositories": ["app"] }),
        "whole-workspace",
    );
    let table = json!({
        "source": { "workspace": WORKSPACE, "repositories": ["app"] },
        "recipe": {
            "commands": [recipe_command()],
            "environment": {
                "NSP3_BUILD_LOG": ws.build_log().display().to_string(),
                "NSP3_HOLD": ws.hold().display().to_string(),
            },
        },
        "cache": { "mode": "whole-workspace" },
    });
    assert_eq!(
        parse_definition("web", &table, &BTreeSet::from(["plain-git".to_string()])).unwrap(),
        web,
        "the helper prepares the same definition"
    );
    let heads = GitLsRemote::default();
    let preparer = preparer(&ws, CacheMode::WholeWorkspace);
    let _release = ReleaseOnPanic(&preparer);
    let mut published = prepared(
        preparer
            .maintain(&request(&web, &heads), &ws.source(), WhenBusy::Wait)
            .await
            .expect("first preparation"),
    );

    assert_eq!(
        PREPARATION_STAGES.len(),
        4,
        "every new abort point is exercised"
    );
    for (index, stage) in PREPARATION_STAGES.iter().enumerate() {
        let version = 2 + index as u32;
        move_member(&ws, "app", version);
        let job = CrashJob {
            state: ws.state_dir(),
            cache_dir: ws.dirs.cache_dir.clone(),
            materializer_state: ws.dirs.state_dir.clone(),
            fixture_root: ws.fixture.root.clone(),
            build_log: ws.build_log(),
            hold: ws.hold(),
            tenant: ws.tenant.clone(),
            definition: table.clone(),
        };
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "nsp3_crash_helper", "--nocapture"])
            .env(CRASH_HELPER_ENV, serde_json::to_string(&job).unwrap())
            .env(ABORT_AT_ENV, stage)
            .status()
            .expect("run the crash helper");
        log.line(format!("stage {stage}: {status:?}"));
        assert_eq!(
            status.signal(),
            Some(SIGABRT),
            "stage {stage}: the helper must die there ({status:?})"
        );

        // No baseline is published from a partial build: the publication is
        // the previous one, and the stamp is not recorded.
        assert_eq!(
            preparer.state().publication(&key("web")).unwrap().as_ref(),
            Some(&published),
            "stage {stage}: the previous publication stands"
        );
        assert_eq!(
            preparer.state().stamps(&key("web")).load(WORKSPACE, "web").unwrap().as_ref(),
            Some(&published.stamp),
            "stage {stage}"
        );
        let baselines: Vec<String> =
            preparer.views().baselines().unwrap().into_iter().map(|b| b.id).collect();
        let captured = baselines.iter().filter(|id| **id != published.baseline_id).count();
        let expect_captured = usize::from(*stage == "before-publication");
        assert_eq!(
            captured, expect_captured,
            "stage {stage}: a baseline is captured only after the recipe and the records: \
             {baselines:?}"
        );
        // No artifact record points at missing content.
        let (held, recorded) = store_and_records(&preparer);
        let dangling: Vec<&String> = recorded.difference(&held).collect();
        assert!(
            dangling.is_empty(),
            "stage {stage}: records without content: {dangling:?}"
        );
        let records_expected = if *stage == "produced" || *stage == "before-record" {
            held.len() - 1
        } else {
            held.len()
        };
        assert_eq!(
            recorded.len(),
            records_expected,
            "stage {stage}: {held:?} {recorded:?}"
        );

        // The next preparation completes.
        let next = prepared(
            preparer
                .maintain(&request(&web, &heads), &ws.source(), WhenBusy::Wait)
                .await
                .unwrap_or_else(|error| panic!("stage {stage}: the next preparation: {error}")),
        );
        assert_eq!(
            next.stamp.commit_map["app"].commit,
            head(&ws, "app"),
            "stage {stage}"
        );
        let baseline = preparer.views().baseline(&next.baseline_id).unwrap();
        let out = std::fs::read_to_string(baseline.root.join("app/target/out.txt")).unwrap();
        assert_eq!(out.trim(), marker("app", version), "stage {stage}");

        // No content is left without an owning record, and nothing of the
        // crashed attempt is left below `roots/`.
        let (held, recorded) = store_and_records(&preparer);
        assert_eq!(held, recorded, "stage {stage}: every artifact is recorded");
        let owned: BTreeSet<String> =
            preparer.views().baselines().unwrap().into_iter().map(|b| b.id).collect();
        assert_eq!(
            roots(&preparer),
            owned,
            "stage {stage}: roots are owned by baselines"
        );
        published = next;
    }
    teardown(&preparer, &mut log);
}

// ---------------------------------------------------------------------------
// The trust rule (the safe answer to the open question)
// ---------------------------------------------------------------------------

/// A definition from an untrusted layer is refused before anything is
/// fetched or written; the same definition from a trusted layer prepares.
/// @tag nsp3
#[tokio::test(flavor = "multi_thread")]
async fn nsp3_untrusted_definition_recipe_is_not_run() {
    let mut log = TestLog::new("nsp3_untrusted_definition_recipe_is_not_run");
    let ws = workspace(&mut log, &["app"], &[("web", &["app"])], &[]);
    let web = definition(
        &ws,
        "web",
        json!({ "workspace": WORKSPACE, "repositories": ["app"] }),
        "whole-workspace",
    );
    let heads = GitLsRemote::default();
    let preparer = preparer(&ws, CacheMode::WholeWorkspace);
    let _release = ReleaseOnPanic(&preparer);
    let mut untrusted = request(&web, &heads);
    untrusted.trusted = false;
    untrusted.origin_scope = "workspace-file";
    let error = preparer
        .maintain(&untrusted, &ws.source(), WhenBusy::Wait)
        .await
        .expect_err("an untrusted recipe is refused");
    assert!(error.to_string().contains("untrusted"), "{error}");
    assert!(builds(&ws).is_empty(), "nothing was built");
    assert!(roots(&preparer).is_empty(), "nothing was materialized");
    // `resolve` creates the materializer's cache when it fetches.
    assert!(
        !ws.dirs.cache_dir.exists(),
        "nothing was fetched: {}",
        ws.dirs.cache_dir.display()
    );
    // Negative control.
    prepared(
        preparer
            .maintain(&request(&web, &heads), &ws.source(), WhenBusy::Wait)
            .await
            .expect("a trusted definition prepares"),
    );
    teardown(&preparer, &mut log);
}
