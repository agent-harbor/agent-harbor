// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA2 end-to-end: the conformance suite against the plain Git adapter
//! process, and the preparer's checks against deliberately broken
//! materializers.
//!
//! Everything is real: the adapter and the fixture materializer are the
//! crate's own executables, the workspace is a multi-repository Git fixture
//! with local bare `file://` remotes (`ah_repo::test_helpers::multi_repo`),
//! `plan` runs in the Linux session sandbox, and every check is the
//! production preparer's. The fixture materializer (`ah-materializer-fixture`)
//! is the plain Git adapter with injected faults; it is the negative control
//! the campaign asks for, not a mock of a boundary.
//!
//! A host that cannot create unprivileged user namespaces cannot run the
//! sandbox; the tests then record a tracked skip (`ci-skip-tracker`), as the
//! sandbox's own end-to-end tests do. The session sandbox is Linux-only, so
//! the file is too.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use ah_project_materializer::conformance::{
    ConformanceFixture, ConformanceOptions, ConformanceReport, checks, compare_fingerprints,
    fingerprint, run_conformance,
};
use ah_project_materializer::invocation::{InvocationState, InvocationStore};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::verify::git_head;
use ah_project_materializer::{
    CancelToken, InvocationKey, Isolation, PreparerDirs, PreparerOptions,
    ProjectMaterializerClient, ProjectMaterializerError, ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MEMBERSHIP: &str = ".agents/projects.toml";

/// A per-test log under the target directory, named on failure only.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("wa2");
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
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Whether this host can run the session sandbox (unprivileged user, mount,
/// PID and network namespaces), probed with `unshare(2)` in a throwaway child
/// so a sandbox bug cannot pass for a missing capability. Records a tracked
/// skip when it cannot.
fn sandbox_available(log: &mut TestLog) -> bool {
    use nix::sched::{CloneFlags, unshare};
    use std::os::unix::process::CommandExt as _;
    let flags = CloneFlags::CLONE_NEWUSER
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNET
        | CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWIPC;
    let mut probe = std::process::Command::new("sh");
    probe.args(["-c", "exit 0"]);
    // SAFETY: only the unshare(2) syscall runs in the forked child before exec.
    unsafe {
        probe.pre_exec(move || unshare(flags).map_err(std::io::Error::from));
    }
    match probe.status() {
        Ok(status) if status.success() => true,
        other => {
            let reason = format!("host cannot create unprivileged user namespaces: {other:?}");
            log.line(&reason);
            ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
            false
        }
    }
}

/// The workspace: `app` depends on `lib`; project `web` holds `app`, project
/// `tools` holds `tool`. Every member has two commits (so a parent exists),
/// and the membership file is committed to the root. Git in this process and
/// its children uses the fixture's isolated configuration and a private HOME.
struct Workspace {
    fixture: WorkspaceFixture,
    home: PathBuf,
    work: tempfile::TempDir,
    commits: BTreeMap<String, String>,
}

fn workspace(log: &mut TestLog) -> Workspace {
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let fixture = WorkspaceFixture::builder()
        .member("app")
        .member("lib")
        .member("tool")
        .project("web", &["app"])
        .project("tools", &["tool"])
        .depends_on("app", "lib")
        .build()
        .expect("fixture");
    let mut commits = BTreeMap::new();
    for name in ["app", "lib", "tool"] {
        let commit = fixture
            .commit_and_push(
                name,
                &[("src/main.txt", &format!("{name} v2\n"))],
                "second commit",
            )
            .expect("commit");
        commits.insert(name.to_string(), commit);
    }
    fixture.commit_membership(MEMBERSHIP).expect("membership");
    let home = fixture.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // SAFETY: nextest runs each test in its own process; set before any thread
    // that reads the environment is started.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    }
    let work = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("work dir");
    log.line(format!(
        "fixture at {}, work at {}",
        fixture.base.display(),
        work.path().display()
    ));
    Workspace {
        fixture,
        home,
        work,
        commits,
    }
}

fn source(ws: &Workspace) -> SourceSpec {
    SourceSpec {
        repository: ws.fixture.root.display().to_string(),
        revision: "HEAD".to_string(),
    }
}

fn descriptor(id: &str, argv: Vec<String>) -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: id.to_string(),
        argv,
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    }
}

fn git_adapter() -> ProjectMaterializerDescriptor {
    descriptor(
        "plain-git",
        vec![env!("CARGO_BIN_EXE_ah-git-materializer").to_string()],
    )
}

fn fixture_materializer(extra: &[&str]) -> ProjectMaterializerDescriptor {
    let mut argv = vec![env!("CARGO_BIN_EXE_ah-materializer-fixture").to_string()];
    argv.extend(extra.iter().map(|arg| arg.to_string()));
    descriptor("fixture", argv)
}

fn conformance_fixture(ws: &Workspace, work: &Path) -> ConformanceFixture {
    std::fs::create_dir_all(work).expect("work");
    ConformanceFixture {
        source: source(ws),
        projects: vec!["web".to_string()],
        repositories: None,
        unknown_project: "mobile".to_string(),
        expected_closure: [("app", &ws.commits["app"]), ("lib", &ws.commits["lib"])]
            .into_iter()
            .map(|(id, commit)| (id.to_string(), commit.clone()))
            .collect(),
        watched_roots: vec![ws.fixture.base.clone()],
        work_dir: work.to_path_buf(),
        // A directory of `app` (`src/`, committed above), so that the
        // path-prefix check does not depend on what a broken `materialize`
        // published.
        path_prefix: Some(("app".to_string(), "src".to_string())),
    }
}

async fn conform(
    descriptor: &ProjectMaterializerDescriptor,
    fixture: &ConformanceFixture,
    log: &mut TestLog,
) -> ConformanceReport {
    let report = run_conformance(
        descriptor,
        fixture,
        ConformanceOptions {
            isolation: Isolation::Sandbox,
        },
    )
    .await;
    log.line(format!("conformance of {:?}:\n{report}", descriptor.argv));
    report
}

/// A preparer whose pure operations are sandboxed and whose fetches run
/// unconfined, as WA2 ran them. These tests hold the publication checks
/// (plan judgement, result verification, invocation keys, killing a
/// materializer's process group), which must hold whatever the fetches'
/// confinement, and the unconfined path is the one `ah workspace
/// materialize` uses. Confined fetches have their own test
/// (`wa5_confined_fetch_e2e.rs`).
fn preparer(
    descriptor: ProjectMaterializerDescriptor,
    dirs: &PreparerDirs,
) -> ProjectMaterializerPreparer {
    ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(descriptor).expect("client"),
        dirs.clone(),
        PreparerOptions {
            isolation: Isolation::Sandbox,
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    )
}

fn staging_leftovers(parent: &Path) -> Vec<String> {
    std::fs::read_dir(parent)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".ah-materialize-"))
                .collect()
        })
        .unwrap_or_default()
}

/// The conformance suite passes against the plain Git adapter process: `plan`
/// runs in the sandbox with no network and a read-only filesystem, retrying
/// `materialize` with the same key is idempotent (also after a preparer
/// restart), and a killed `materialize` — killed as it starts, and killed in
/// the middle of writing — publishes nothing. Deliberately broken fixture
/// materializers fail the suite on exactly the expected checks.
/// @tag wa2
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2_materializer_conformance_git_adapter() {
    let mut log = TestLog::new("e2e_wa2_materializer_conformance_git_adapter");
    if !sandbox_available(&mut log) {
        return;
    }
    let ws = workspace(&mut log);

    // The adapter conforms.
    let report = conform(
        &git_adapter(),
        &conformance_fixture(&ws, &ws.work.path().join("adapter")),
        &mut log,
    )
    .await;
    assert_eq!(
        report.checks.len(),
        checks::ALL.len(),
        "vacuity: every check ran ({})",
        log.path.display()
    );
    assert!(
        report.passed(),
        "the plain Git adapter fails conformance:\n{report}"
    );
    let cache = ws.work.path().join("adapter/cache/plain-git");
    let cache_entries = std::fs::read_dir(&cache).map(|d| d.count()).unwrap_or(0);
    assert!(
        cache_entries > 0,
        "vacuity: resolve wrote its cache at {}",
        cache.display()
    );

    // The same suite through its command-line runner, given only executable
    // paths: the adapter passes, a broken fixture fails on `plan-is-pure`.
    let runner = ah_test_paths::require_executable("ah-materializer-conformance");
    let mut run_runner = |name: &str, argv: &[String]| {
        let mut command = std::process::Command::new(&runner);
        command
            .arg("--source")
            .arg(format!("{}@HEAD", ws.fixture.root.display()))
            .args(["--project", "web", "--unknown-project", "mobile"])
            .arg("--expect")
            .arg(format!("app={}", ws.commits["app"]))
            .arg("--expect")
            .arg(format!("lib={}", ws.commits["lib"]))
            .arg("--watch")
            .arg(&ws.fixture.base)
            .arg("--work-dir")
            .arg(ws.work.path().join(format!("runner-{name}")))
            .args([
                "--capability",
                "network.fetch",
                "--capability",
                "credentials.repository",
            ])
            .arg("--")
            .args(argv);
        let output = command.reliable_output().expect("run the conformance runner");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        log.line(format!("runner {name}: {}\n{stdout}", output.status));
        (output.status.code(), stdout)
    };
    let (code, stdout) = run_runner("adapter", &git_adapter().argv);
    assert_eq!(code, Some(0), "the runner fails the adapter:\n{stdout}");
    assert!(stdout.contains("all 13 checks passed"), "{stdout}");
    let broken = fixture_materializer(&["--fault", "write-during-plan"]).argv;
    let (code, stdout) = run_runner("broken", &broken);
    assert_eq!(
        code,
        Some(1),
        "the runner passes a broken fixture:\n{stdout}"
    );
    assert!(stdout.contains("FAIL    plan-is-pure"), "{stdout}");

    // Killed in the middle of writing: the fixture clones every repository,
    // then sleeps; it is killed once a repository is in its staging directory.
    let dirs = PreparerDirs {
        cache_dir: ws.work.path().join("kill/cache"),
        state_dir: ws.work.path().join("kill/state"),
    };
    let slow = preparer(
        fixture_materializer(&["--fault", "slow-materialize"]),
        &dirs,
    );
    let snapshot = slow.resolve(&source(&ws)).await.expect("resolve");
    let projects = vec!["web".to_string()];
    let planned = slow.plan(&snapshot, &projects, None).await.expect("plan");
    assert_eq!(
        planned.isolation,
        Isolation::Sandbox,
        "plan ran in the sandbox"
    );
    let destinations = ws.work.path().join("kill/destinations");
    std::fs::create_dir_all(&destinations).expect("destinations");
    let destination = destinations.join("mid-flight");
    let authorized = slow
        .authorize(
            &planned.plan,
            &snapshot,
            &projects,
            None,
            None,
            &destination,
        )
        .expect("authorized");
    let key = InvocationKey::new("killed-mid-flight").expect("key");
    let cancel = CancelToken::new();
    let watcher = {
        let cancel = cancel.clone();
        let destinations = destinations.clone();
        tokio::spawn(async move {
            // Wait until a repository has been written into the staging
            // directory, then kill.
            loop {
                let written = staging_leftovers(&destinations)
                    .iter()
                    .any(|staging| destinations.join(staging).join("app/.git").exists());
                if written {
                    cancel.cancel();
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };
    let outcome = tokio::time::timeout(
        Duration::from_secs(120),
        slow.materialize(&authorized, &key, Some(&cancel)),
    )
    .await
    .expect("the kill ended materialize");
    assert!(
        watcher.await.expect("watcher"),
        "vacuity: the kill came after a repository was written"
    );
    assert!(
        matches!(outcome, Err(ProjectMaterializerError::Cancelled { .. })),
        "a killed materialize must fail as cancelled: {outcome:?}"
    );
    assert!(
        !destination.exists(),
        "a killed materialize published its destination"
    );
    assert!(
        staging_leftovers(&destinations).is_empty(),
        "the partial staging directory was discarded"
    );
    let record = InvocationStore::new(&dirs.state_dir)
        .load(&key)
        .expect("record")
        .expect("a record");
    assert!(
        matches!(record.state, InvocationState::Started { .. }),
        "the key stays started: {record:?}"
    );

    // A restarted preparer — the conforming adapter this time — completes the
    // key, and a second restart finds it published without invoking anything.
    let restarted = preparer(git_adapter(), &dirs);
    let done = restarted
        .materialize(&authorized, &key, None)
        .await
        .expect("retry after the kill");
    assert!(
        done.invoked && destination.is_dir(),
        "the retry materialized"
    );
    for repo in &planned.plan.repositories {
        let head = git_head(&destination.join(&repo.path)).expect("git head");
        assert_eq!(head.commit, repo.commit, "{} at its pinned commit", repo.id);
    }
    let again = preparer(git_adapter(), &dirs)
        .materialize(&authorized, &key, None)
        .await
        .expect("idempotent");
    assert!(
        !again.invoked,
        "a second restart re-invoked the materializer"
    );
    assert_eq!(
        again.result, done.result,
        "the retry returned the recorded result"
    );

    // Negative control: broken materializers fail exactly the expected checks.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address").to_string();
    let cases: [(&str, Vec<&str>, Vec<&str>); 3] = [
        (
            "write-during-plan",
            vec!["--fault", "write-during-plan"],
            vec![checks::PLAN_PURE],
        ),
        (
            "network-during-plan",
            vec!["--fault", "network-during-plan", "--connect", &address],
            vec![checks::PLAN_PURE],
        ),
        (
            "wrong-layout",
            vec!["--fault", "wrong-layout"],
            vec![
                checks::MATERIALIZE_MATCHES,
                checks::RETRY_IDEMPOTENT,
                checks::KILLED_PUBLISHES_NOTHING,
            ],
        ),
    ];
    for (name, args, expected) in cases {
        let report = conform(
            &fixture_materializer(&args),
            &conformance_fixture(&ws, &ws.work.path().join(format!("broken-{name}"))),
            &mut log,
        )
        .await;
        assert_eq!(
            report.checks.len(),
            checks::ALL.len(),
            "{name}: every check ran"
        );
        assert_eq!(
            report.not_passed(),
            expected,
            "{name} failed other checks than expected:\n{report}"
        );
    }
    // Vacuity of the network case: unconfined, the same fixture's `plan`
    // reaches the listener and succeeds, so it is the sandbox that cut it off.
    let network_fixture =
        fixture_materializer(&["--fault", "network-during-plan", "--connect", &address]);
    let unconfined_dirs = PreparerDirs {
        cache_dir: ws.work.path().join("unconfined-network/cache"),
        state_dir: ws.work.path().join("unconfined-network/state"),
    };
    let unconfined = ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(network_fixture).expect("client"),
        unconfined_dirs,
        PreparerOptions {
            isolation: Isolation::Unconfined,
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    );
    let snapshot = unconfined.resolve(&source(&ws)).await.expect("resolve");
    let planned = unconfined
        .plan(&snapshot, &["web".to_string()], None)
        .await
        .expect("unconfined, the network fixture's plan reaches the listener");
    assert_eq!(planned.isolation, Isolation::Unconfined);
    drop(listener);
}

/// A materializer whose result differs from the authorized plan — other
/// commits, another layout, a checkout that contradicts its report, a stray
/// entry — has its result refused and nothing published. A non-empty
/// destination is refused before the materializer is invoked. A filesystem
/// diff shows `resolve` wrote only inside the preparer cache. A conforming
/// fixture publishes the same plan.
/// @tag wa2
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2_materialize_result_must_match_authorized_plan() {
    let mut log = TestLog::new("e2e_wa2_materialize_result_must_match_authorized_plan");
    if !sandbox_available(&mut log) {
        return;
    }
    let ws = workspace(&mut log);
    let dirs = PreparerDirs {
        cache_dir: ws.work.path().join("cache"),
        state_dir: ws.work.path().join("state"),
    };
    let projects = vec!["web".to_string()];

    // resolve writes only inside the preparer cache. The preparer records the
    // snapshot it resolved under its state directory (for pure previews,
    // WA4); that write is the preparer's, not the materializer's, and is
    // checked below.
    let watched = [ws.fixture.base.clone(), ws.work.path().to_path_buf()];
    let excluded = [dirs.cache_dir.clone(), dirs.state_dir.join("snapshots")];
    // The preparer's state directory exists wherever a preparer runs; only
    // its snapshot record is written by `resolve`.
    std::fs::create_dir_all(&dirs.state_dir).expect("state directory");
    let fingerprint_all = || {
        let mut all = BTreeMap::new();
        for root in &watched {
            all.extend(fingerprint(root, &excluded));
        }
        all
    };
    let before = fingerprint_all();
    let adapter = preparer(git_adapter(), &dirs);
    let snapshot = adapter.resolve(&source(&ws)).await.expect("resolve");
    let after = fingerprint_all();
    log.line(format!("resolve: {} entries watched", before.len()));
    if let Err(diff) = compare_fingerprints(&before, &after) {
        panic!("resolve wrote outside the preparer cache: {diff}");
    }
    let cached = fingerprint(&dirs.cache_dir, &[]);
    assert!(
        cached.len() > 3,
        "vacuity: resolve wrote inside the cache ({} entries)",
        cached.len()
    );
    // The only other write is the preparer's record of the snapshot, which a
    // pure preview plans from without fetching.
    let resolved_source = source(&ws);
    assert_eq!(
        ah_project_materializer::snapshots::SnapshotStore::new(&dirs.state_dir)
            .latest(
                "plain-git",
                &resolved_source.repository,
                &resolved_source.revision,
            )
            .expect("read the snapshot record"),
        Some(snapshot.clone()),
        "resolve records the snapshot it resolved"
    );
    // Vacuity of the probe: a write in a watched tree is seen.
    std::fs::write(ws.fixture.root.join("probe.txt"), "x").expect("probe");
    assert!(
        compare_fingerprints(&before, &fingerprint_all()).is_err(),
        "the probe sees writes"
    );
    std::fs::remove_file(ws.fixture.root.join("probe.txt")).expect("unprobe");

    let planned = adapter.plan(&snapshot, &projects, None).await.expect("plan");
    let destinations = ws.work.path().join("destinations");
    std::fs::create_dir_all(&destinations).expect("destinations");

    for (fault, expected) in [
        ("wrong-commit", "the plan pins"),
        ("wrong-layout", "is missing at"),
        ("lie-about-checkout", "on disk, the plan pins"),
        ("extra-entry", "stray.txt is not part of the planned layout"),
    ] {
        let destination = destinations.join(fault);
        let broken = preparer(fixture_materializer(&["--fault", fault]), &dirs);
        let authorized = broken
            .authorize(
                &planned.plan,
                &snapshot,
                &projects,
                None,
                None,
                &destination,
            )
            .expect("authorized");
        let key = InvocationKey::new(format!("refused-{fault}")).expect("key");
        let outcome = broken.materialize(&authorized, &key, None).await;
        log.line(format!("{fault}: {outcome:?}"));
        match outcome {
            Err(ProjectMaterializerError::ResultMismatch { mismatches }) => assert!(
                mismatches.iter().any(|m| m.contains(expected)),
                "{fault}: {mismatches:?} does not say {expected:?}"
            ),
            other => panic!("{fault}: the result was not refused: {other:?}"),
        }
        assert!(!destination.exists(), "{fault}: something was published");
        let record =
            InvocationStore::new(&dirs.state_dir).load(&key).expect("load").expect("record");
        assert!(
            matches!(record.state, InvocationState::Failed { .. }),
            "{fault}: {record:?}"
        );
    }
    assert!(
        staging_leftovers(&destinations).is_empty(),
        "no staging directory is left behind"
    );

    // A non-empty destination is refused before the materializer runs.
    let marker = ws.work.path().join("marker.jsonl");
    let marked = || fixture_materializer(&["--marker", marker.to_str().expect("utf-8")]);
    let occupied = destinations.join("occupied");
    let authorized = preparer(marked(), &dirs)
        .authorize(&planned.plan, &snapshot, &projects, None, None, &occupied)
        .expect("authorized");
    std::fs::create_dir_all(&occupied).expect("occupied");
    std::fs::write(occupied.join("keep.txt"), "mine").expect("keep");
    let outcome = preparer(marked(), &dirs)
        .materialize(
            &authorized,
            &InvocationKey::new("occupied").expect("key"),
            None,
        )
        .await;
    assert!(
        matches!(outcome, Err(ProjectMaterializerError::Destination(_))),
        "a non-empty destination was not refused: {outcome:?}"
    );
    assert!(
        !marker.exists(),
        "the materializer ran for a non-empty destination"
    );
    assert_eq!(
        std::fs::read_to_string(occupied.join("keep.txt")).expect("keep"),
        "mine"
    );

    // Negative control: a conforming fixture publishes the same plan.
    let published = destinations.join("conforming");
    let conforming = preparer(marked(), &dirs);
    let authorized = conforming
        .authorize(&planned.plan, &snapshot, &projects, None, None, &published)
        .expect("authorized");
    let done = conforming
        .materialize(
            &authorized,
            &InvocationKey::new("conforming").expect("key"),
            None,
        )
        .await
        .expect("a conforming result is published");
    assert!(done.invoked && published.is_dir());
    assert!(
        marker.exists(),
        "vacuity: the marker records a run of the fixture"
    );
    for repo in &planned.plan.repositories {
        let head = git_head(&published.join(&repo.path)).expect("head");
        assert_eq!(head.commit, repo.commit, "{}", repo.id);
    }
    assert_eq!(
        planned.plan.repositories.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["app", "lib"],
        "the closure of web is app and its dependency lib"
    );
    let _ = &ws.home;
}

/// Durable invocation keys under concurrency and across a crash between
/// verification and publication.
///
/// - Two preparers (separate instances over one state directory, as two
///   processes would be) materialize one plan under one key at the same time:
///   both succeed, the materializer runs once, and the other preparer returns
///   the published result.
/// - A record left `verified` by a crash before the rename is finished by the
///   next preparer only if the staging directory still verifies: a staging
///   directory changed while no preparer watched it is discarded and the key
///   materialized afresh; an intact one is published without invoking anything
///   (the control).
/// @tag wa2
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_wa2_invocation_keys_serialize_and_reverify() {
    let mut log = TestLog::new("e2e_wa2_invocation_keys_serialize_and_reverify");
    if !sandbox_available(&mut log) {
        return;
    }
    let ws = workspace(&mut log);
    let dirs = PreparerDirs {
        cache_dir: ws.work.path().join("keys/cache"),
        state_dir: ws.work.path().join("keys/state"),
    };
    let projects = vec!["web".to_string()];
    let first = preparer(git_adapter(), &dirs);
    let snapshot = first.resolve(&source(&ws)).await.expect("resolve");
    let planned = first.plan(&snapshot, &projects, None).await.expect("plan");
    let destinations = ws.work.path().join("keys/destinations");
    std::fs::create_dir_all(&destinations).expect("destinations");

    // Concurrent preparers, one key.
    let destination = destinations.join("concurrent");
    let authorized = first
        .authorize(
            &planned.plan,
            &snapshot,
            &projects,
            None,
            None,
            &destination,
        )
        .expect("authorized");
    let key = InvocationKey::new("concurrent").expect("key");
    let second = preparer(git_adapter(), &dirs);
    let (a, b) = tokio::join!(
        first.materialize(&authorized, &key, None),
        second.materialize(&authorized, &key, None),
    );
    log.line(format!("concurrent outcomes: {a:?} / {b:?}"));
    let (a, b) = (a.expect("first preparer"), b.expect("second preparer"));
    assert_eq!(
        [a.invoked, b.invoked].iter().filter(|invoked| **invoked).count(),
        1,
        "exactly one preparer ran the materializer"
    );
    assert_eq!(a.result, b.result, "both report the one published result");
    assert!(
        staging_leftovers(&destinations).is_empty(),
        "no staging directory is left behind"
    );
    for repo in &planned.plan.repositories {
        let head = git_head(&destination.join(&repo.path)).expect("head");
        assert_eq!(head.commit, repo.commit, "{}", repo.id);
    }

    // A crash between verification and publication, simulated by moving the
    // published tree back to a staging directory and recording `verified`.
    let store = InvocationStore::new(&dirs.state_dir);
    for (name, tamper) in [("intact", false), ("tampered", true)] {
        let destination = destinations.join(name);
        let authorized = first
            .authorize(
                &planned.plan,
                &snapshot,
                &projects,
                None,
                None,
                &destination,
            )
            .expect("authorized");
        let key = InvocationKey::new(format!("crash-{name}")).expect("key");
        let done = first.materialize(&authorized, &key, None).await.expect("materialize");
        let staging = destinations.join(format!(".{name}.ah-materialize-{key}-1"));
        std::fs::rename(&destination, &staging).expect("unpublish");
        if tamper {
            std::fs::write(staging.join("planted.txt"), "not in the plan").expect("tamper");
        }
        let mut record = store.load(&key).expect("load").expect("record");
        record.state = InvocationState::Verified {
            staging: staging.clone(),
            result: done.result.clone(),
        };
        store.save(&record).expect("save");

        let retried = preparer(git_adapter(), &dirs)
            .materialize(&authorized, &key, None)
            .await
            .unwrap_or_else(|error| panic!("{name}: the retry failed: {error}"));
        assert_eq!(
            retried.invoked, tamper,
            "{name}: an intact staging directory is published as recorded; a \
             changed one is discarded and the key materialized again"
        );
        assert!(
            !destination.join("planted.txt").exists(),
            "{name}: the planted file was published"
        );
        assert!(
            staging_leftovers(&destinations).is_empty(),
            "{name}: the staging directory is gone"
        );
        let record = store.load(&key).expect("load").expect("record");
        assert!(
            matches!(record.state, InvocationState::Published { .. }),
            "{name}: the key ends published: {record:?}"
        );
    }
}

/// Tracked branches (`specs/Workspace-Repositories.md` §"Tracked branches"),
/// through the real adapter process and the production preparer, against
/// local bare remotes: a declared `track` is reported as declared (a listed
/// branch the remote lacks included); without one, a branch `ref` tracks that
/// branch, an absent `ref` tracks the branch the remote's `HEAD` names (here
/// `trunk`, not `main`, so the default is read from the remote), a tag or a
/// commit tracks nothing, and `track = []` tracks nothing. Malformed `track`
/// entries and an unknown repository key are membership errors of `resolve`.
/// The golden `plan` response carrying `track` validates against the
/// published schema; a non-string entry does not.
/// @tag wa2
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2_membership_track_branches() {
    use ah_project_materializer::protocol::{ErrorCode, Operation};
    use ah_project_materializer::schema::{Definition, Direction, validate};

    let mut log = TestLog::new("e2e_wa2_membership_track_branches");
    if !sandbox_available(&mut log) {
        return;
    }
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let fixture = WorkspaceFixture::builder()
        .member("tracked")
        .member("branchref")
        .member("headref")
        .member("tagged")
        .member("pinned")
        .member("untracked")
        .project(
            "all",
            &[
                "tracked",
                "branchref",
                "headref",
                "tagged",
                "pinned",
                "untracked",
            ],
        )
        .build()
        .expect("fixture");
    let home = fixture.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // SAFETY: nextest runs each test in its own process; set before any thread
    // that reads the environment is started.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    }
    let url = |name: &str| fixture.remote(name).expect("remote").url.clone();
    let git_in = |name: &str, args: &[&str]| {
        fixture.git(&fixture.member(name).expect("member"), args).expect("git")
    };
    // `branchref` gets a `develop` branch; `headref`'s remote `HEAD` names
    // `trunk`; `tagged` gets the tag `v1`; `pinned` is pinned to its commit.
    git_in(
        "branchref",
        &["push", "--quiet", "origin", "HEAD:refs/heads/develop"],
    );
    git_in(
        "headref",
        &["push", "--quiet", "origin", "HEAD:refs/heads/trunk"],
    );
    let headref_remote = fixture.remote("headref").expect("remote").path.clone();
    fixture
        .git(
            &headref_remote,
            &["symbolic-ref", "HEAD", "refs/heads/trunk"],
        )
        .expect("remote HEAD");
    git_in("tagged", &["tag", "v1"]);
    git_in("tagged", &["push", "--quiet", "origin", "refs/tags/v1"]);
    let pinned_commit = git_in("pinned", &["rev-parse", "HEAD"]);

    let membership = format!(
        "[repositories.tracked]\npath = \"tracked\"\nurl = \"{}\"\nref = \"main\"\n\
         track = [\"main\", \"release\"]\n\n\
         [repositories.branchref]\npath = \"branchref\"\nurl = \"{}\"\nref = \"develop\"\n\n\
         [repositories.headref]\npath = \"headref\"\nurl = \"{}\"\n\n\
         [repositories.tagged]\npath = \"tagged\"\nurl = \"{}\"\nref = \"v1\"\n\n\
         [repositories.pinned]\npath = \"pinned\"\nurl = \"{}\"\nref = \"{pinned_commit}\"\n\n\
         [repositories.untracked]\npath = \"untracked\"\nurl = \"{}\"\nref = \"main\"\n\
         track = []\n\n\
         [projects.all]\nrepositories = [\"tracked\", \"branchref\", \"headref\", \"tagged\", \
         \"pinned\", \"untracked\"]\n",
        url("tracked"),
        url("branchref"),
        url("headref"),
        url("tagged"),
        url("pinned"),
        url("untracked"),
    );
    let commit_membership = |text: &str, message: &str| {
        fixture
            .commit_files(&fixture.root, &[(MEMBERSHIP, text)], message)
            .expect("commit membership")
    };
    let good = commit_membership(&membership, "membership with tracked branches");
    log.line(format!("membership at {good}:\n{membership}"));

    let work = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("work dir");
    let dirs = PreparerDirs {
        cache_dir: work.path().join("cache"),
        state_dir: work.path().join("state"),
    };
    let preparer = preparer(git_adapter(), &dirs);
    let source_at = |commit: &str| SourceSpec {
        repository: fixture.root.display().to_string(),
        revision: commit.to_string(),
    };
    let snapshot = preparer.resolve(&source_at(&good)).await.expect("resolve");
    let planned = preparer.plan(&snapshot, &["all".to_string()], None).await.expect("plan");
    assert_eq!(
        planned.isolation,
        Isolation::Sandbox,
        "plan ran in the sandbox"
    );
    let track: BTreeMap<String, Vec<String>> = planned
        .plan
        .repositories
        .iter()
        .map(|repo| (repo.id.clone(), repo.track.clone()))
        .collect();
    log.line(format!("planned track: {track:?}"));
    let expected: BTreeMap<String, Vec<String>> = [
        ("tracked", vec!["main", "release"]),
        ("branchref", vec!["develop"]),
        ("headref", vec!["trunk"]),
        ("tagged", vec![]),
        ("pinned", vec![]),
        ("untracked", vec![]),
    ]
    .into_iter()
    .map(|(id, branches)| {
        (
            id.to_string(),
            branches.into_iter().map(str::to_string).collect(),
        )
    })
    .collect();
    assert_eq!(
        track,
        expected,
        "each repository's track ({})",
        log.path.display()
    );
    // The plan as the adapter answered it validates against the schema.
    let response = serde_json::json!({
        "protocol_version": PROTOCOL_VERSION,
        "operation": "plan",
        "result": planned.plan,
    });
    validate(
        Definition::Message(Operation::Plan, Direction::Response),
        &response,
    )
    .unwrap_or_else(|e| panic!("the adapter's plan violates the schema: {e:?}"));

    // Malformed declarations are membership errors, each at its own commit.
    let tracked_line = "track = [\"main\", \"release\"]";
    for (case, replacement) in [
        ("empty entry", "track = [\"\"]"),
        ("refs/ prefix", "track = [\"refs/heads/main\"]"),
        ("glob", "track = [\"feature/*\"]"),
        ("repeated entry", "track = [\"main\", \"main\"]"),
        ("unknown key", "track = [\"main\"]\nfollow = [\"main\"]"),
    ] {
        let broken = membership.replace(tracked_line, replacement);
        assert_ne!(
            broken, membership,
            "{case}: the case changes the membership"
        );
        let commit = commit_membership(&broken, case);
        match preparer.resolve(&source_at(&commit)).await {
            Err(ProjectMaterializerError::Refused { error, .. }) => {
                log.line(format!("{case}: refused: {}", error.message));
                assert_eq!(
                    error.code,
                    ErrorCode::InvalidMembership,
                    "{case}: {}",
                    error.message
                );
            }
            other => panic!("{case}: not refused as a membership error: {other:?}"),
        }
    }

    // Negative control of the schema: the golden plan response with `track`
    // validates, and the same document with a non-string entry does not.
    let golden_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Schemas/project-materializer.v1.golden/plan.response.json");
    let golden: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&golden_path).expect("golden"))
            .expect("golden JSON");
    assert!(
        golden["result"]["repositories"]
            .as_array()
            .expect("repositories")
            .iter()
            .any(|repo| repo["track"].as_array().is_some_and(|t| !t.is_empty())),
        "vacuity: the golden plan response carries a non-empty track"
    );
    let plan_response = Definition::Message(Operation::Plan, Direction::Response);
    validate(plan_response, &golden).expect("the golden plan response validates");
    let mut wrong = golden.clone();
    wrong["result"]["repositories"][0]["track"] = serde_json::json!(["main", 7]);
    assert!(
        validate(plan_response, &wrong).is_err(),
        "a non-string track entry validates"
    );
}
