// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA2b end-to-end: the Reprobuild adapter process, against a real Reprobuild
//! workspace (`support`) and the real `repro`.
//!
//! Nothing is mocked. The adapter is this crate's own executable, `repro` is
//! the one the dev shell pins (`AH_TEST_REPRO` overrides it), the metadata
//! repository and the member repositories are real Git repositories with
//! local bare `file://` remotes, and the developer's workspace and shared
//! clones pool are made by `repro ws enable`. The conformance suite is
//! `ah_project_materializer::conformance`, and the runner is the
//! `ah-materializer-conformance` binary, both unchanged.
//!
//! The suite verifies the purity of `plan` only in the Linux session sandbox
//! (`Isolation::Sandbox`), which does not exist elsewhere. On Linux the suite
//! must pass in full. Where there is no sandbox the test runs the suite with
//! no isolation and requires every other check to pass and `plan-is-pure` to
//! be the one that reports it did not run in the sandbox (the suite's own
//! words), so the gap is explicit instead of a silent skip.

mod support;

use ah_process_output::ReliableOutput as _;
use ah_project_materializer::conformance::{
    CheckOutcome, ConformanceFixture, ConformanceOptions, ConformanceReport, checks,
    compare_fingerprints, fingerprint, run_conformance,
};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    InvocationKey, Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::reprobuild::{REPOSITORIES, ReprobuildWorkspace};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use support::TestLog;

fn adapter(ws: &ReprobuildWorkspace, config: Value) -> ProjectMaterializerDescriptor {
    let mut config = config;
    config["repro"] = json!(ws.repro);
    ProjectMaterializerDescriptor {
        id: "reprobuild".to_string(),
        argv: vec![env!("CARGO_BIN_EXE_ah-reprobuild-materializer").to_string()],
        protocol_version: PROTOCOL_VERSION,
        config: Some(config),
        required_capabilities: vec![capability::NETWORK_FETCH.to_string()],
        origin: DescriptorOrigin::Builtin,
    }
}

/// The workspace source: the developer's workspace at its committed `HEAD`.
fn source(ws: &ReprobuildWorkspace) -> SourceSpec {
    SourceSpec {
        repository: ws.dev.display().to_string(),
        revision: "HEAD".to_string(),
    }
}

fn isolation() -> Isolation {
    if cfg!(target_os = "linux") {
        Isolation::Sandbox
    } else {
        Isolation::Unconfined
    }
}

fn preparer(descriptor: ProjectMaterializerDescriptor, work: &Path) -> ProjectMaterializerPreparer {
    ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(descriptor).expect("client"),
        PreparerDirs {
            cache_dir: work.join("cache"),
            state_dir: work.join("state"),
        },
        PreparerOptions {
            isolation: isolation(),
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    )
}

fn work_dir(ws: &ReprobuildWorkspace, name: &str) -> PathBuf {
    let dir = ws.base.join("prepared").join(name);
    std::fs::create_dir_all(&dir).expect("work dir");
    dir
}

/// The WA2 conformance suite passes, unchanged, against the Reprobuild
/// adapter on a workspace whose repo-set `shared` is used by two projects.
/// @tag wa2b
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2b_materializer_conformance_reprobuild_adapter() {
    let mut log = TestLog::new("e2e_wa2b_materializer_conformance_reprobuild_adapter");
    let ws = ReprobuildWorkspace::build_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    ws.apply_process_environment();
    let work = work_dir(&ws, "conformance");
    let fixture = ConformanceFixture {
        source: source(&ws),
        projects: vec!["web".to_string()],
        repositories: None,
        unknown_project: "mobile".to_string(),
        // The closure of `web`: its own `app` and the two members of the
        // repo-set `shared`, each at the tip of its fragment's branch.
        expected_closure: ["app", "lib", "util"]
            .into_iter()
            .map(|id| (id.to_string(), ws.tips[id].clone()))
            .collect(),
        watched_roots: vec![ws.base.join("remotes"), ws.dev.clone(), ws.pool.clone()],
        work_dir: work.clone(),
        // Learned from the published layout; the adapter reports schema
        // version 1, so the check is that the preparer refuses to send it a
        // path selection.
        path_prefix: None,
    };
    let report = run_conformance(
        &adapter(&ws, json!({})),
        &fixture,
        ConformanceOptions {
            isolation: isolation(),
        },
    )
    .await;
    log.line(format!("conformance of the Reprobuild adapter:\n{report}"));
    assert_eq!(
        report.checks.len(),
        checks::ALL.len(),
        "vacuity: every check ran ({})",
        log.path().display()
    );
    assert_conforms(&report, &log);
    // Vacuity: `resolve` wrote its cache, with the metadata checkout the
    // commands ran in and the member repositories' fetches.
    let cache = work.join("cache/reprobuild");
    assert!(
        cache.join("sources").is_dir() && cache.join("repositories").is_dir(),
        "vacuity: resolve wrote its cache at {}",
        cache.display()
    );

    // The same suite through its command-line runner, given only the adapter's
    // argv: the second project of the repo-set (`cli`) is selected too.
    if cfg!(target_os = "linux") {
        let runner = ah_test_paths::require_executable("ah-materializer-conformance");
        let output = std::process::Command::new(runner)
            .arg("--source")
            .arg(format!("{}@HEAD", ws.dev.display()))
            .args([
                "--project",
                "web",
                "--project",
                "cli",
                "--unknown-project",
                "mobile",
            ])
            .arg("--watch")
            .arg(ws.base.join("remotes"))
            .arg("--work-dir")
            .arg(work_dir(&ws, "runner"))
            .args(["--capability", "network.fetch"])
            .arg("--config")
            .arg(json!({"repro": ws.repro}).to_string())
            .arg("--")
            .arg(env!("CARGO_BIN_EXE_ah-reprobuild-materializer"))
            .reliable_output()
            .expect("run the conformance runner");
        let stdout = String::from_utf8_lossy(&output.stdout);
        log.line(format!("runner: {}\n{stdout}", output.status));
        assert_eq!(
            output.status.code(),
            Some(0),
            "the runner fails the adapter:\n{stdout}"
        );
        assert!(stdout.contains("all 13 checks passed"), "{stdout}");
    }

    // The two projects share the repo-set: planned together, `lib` and `util`
    // are in the closure once, each with a reason per project.
    let preparer = preparer(adapter(&ws, json!({})), &work_dir(&ws, "shared"));
    let snapshot = preparer.resolve(&source(&ws)).await.expect("resolve");
    let projects = vec!["web".to_string(), "cli".to_string()];
    let planned = preparer.plan(&snapshot, &projects, None).await.expect("plan");
    let ids: Vec<&str> = planned.plan.repositories.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["app", "lib", "tool", "util"], "{ids:?}");
    for shared in ["lib", "util"] {
        let repository = planned.plan.repository(shared).expect("shared member");
        assert_eq!(
            repository.reasons.len(),
            2,
            "{shared}: {:?}",
            repository.reasons
        );
    }
    let catalog: Vec<&str> = planned.plan.catalog.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        catalog,
        ["cli", "shared", "web"],
        "the catalog lists every defined set"
    );
}

/// Every check passes (with a sandbox), or every check but `plan-is-pure`
/// does and that one says it could not be verified (without one).
fn assert_conforms(report: &ConformanceReport, log: &TestLog) {
    if isolation() == Isolation::Sandbox {
        assert!(
            report.passed(),
            "the Reprobuild adapter fails conformance ({}):\n{report}",
            log.path().display()
        );
        return;
    }
    let not_passed = report.not_passed();
    assert_eq!(
        not_passed,
        [checks::PLAN_PURE],
        "without a sandbox exactly plan-is-pure is unverified ({}):\n{report}",
        log.path().display()
    );
    match report.outcome(checks::PLAN_PURE) {
        Some(CheckOutcome::Failed(reason)) => assert!(
            reason.contains("purity is verified only in the sandbox"),
            "{reason}"
        ),
        other => panic!("plan-is-pure: {other:?}"),
    }
}

/// What the probe sees of the developer's host state: their `.repro/`
/// directory, and the shared clones pool (every ref of every bare, the
/// borrower list of each, and its whole tree).
struct HostState {
    repro_dir: ah_project_materializer::conformance::Fingerprint,
    pool_refs: BTreeMap<PathBuf, String>,
    borrowers: BTreeMap<PathBuf, String>,
    pool_tree: ah_project_materializer::conformance::Fingerprint,
}

fn bares(pool: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if dir.join("HEAD").is_file() && dir.join("objects").is_dir() {
            out.push(dir.to_path_buf());
            return;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    walk(&entry.path(), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(pool, &mut out);
    out.sort();
    out
}

fn host_state(ws: &ReprobuildWorkspace) -> HostState {
    let mut pool_refs = BTreeMap::new();
    let mut borrowers = BTreeMap::new();
    let bares = bares(&ws.pool);
    assert!(
        !bares.is_empty(),
        "vacuity: the developer's pool holds bare clones"
    );
    for bare in bares {
        pool_refs.insert(bare.clone(), ws.git(&bare, &["for-each-ref"]));
        borrowers.insert(
            bare.clone(),
            std::fs::read_to_string(bare.join("repro/borrowers")).unwrap_or_default(),
        );
    }
    HostState {
        repro_dir: fingerprint(&ws.dev.join(".repro"), &[]),
        pool_refs,
        borrowers,
        pool_tree: fingerprint(&ws.pool, &[]),
    }
}

fn host_state_changes(before: &HostState, after: &HostState) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if compare_fingerprints(&before.repro_dir, &after.repro_dir).is_err() {
        changed.push(".repro/");
    }
    if before.pool_refs != after.pool_refs {
        changed.push("pool refs");
    }
    if before.borrowers != after.borrowers {
        changed.push("pool borrower list");
    }
    if compare_fingerprints(&before.pool_tree, &after.pool_tree).is_err() {
        changed.push("pool tree");
    }
    changed
}

/// A full `resolve`, `plan` and `materialize` (also of a project pinned by a
/// lock source, which runs `repro ws restore`) leaves the developer's
/// `.repro/`, the host clones pool's refs and its borrower list byte for
/// byte as they were.
/// @tag wa2b
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2b_reprobuild_preparation_leaves_host_state_untouched() {
    let mut log = TestLog::new("e2e_wa2b_reprobuild_preparation_leaves_host_state_untouched");
    let mut ws = ReprobuildWorkspace::build_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    ws.apply_process_environment();
    let before = host_state(&ws);

    // Both the tip-pinned and the snapshot-pinned path.
    let config = json!({"pins": {"web": {"snapshot": "rel"}}});
    let work = work_dir(&ws, "preparation");
    let preparer = preparer(adapter(&ws, config), &work);
    let snapshot = preparer.resolve(&source(&ws)).await.expect("resolve");
    let projects = vec!["web".to_string(), "cli".to_string()];
    let planned = preparer.plan(&snapshot, &projects, None).await.expect("plan");
    let authorized = preparer
        .authorize(
            &planned.plan,
            &snapshot,
            &projects,
            None,
            None,
            &work.join("destinations/published"),
        )
        .expect("authorize");
    std::fs::create_dir_all(work.join("destinations")).expect("destinations");
    let key = InvocationKey::new("wa2b-preparation").expect("key");
    let published = preparer.materialize(&authorized, &key, None).await.expect("materialize");
    log.line(format!(
        "materialized {} repositories",
        published.result.repositories.len()
    ));
    assert_eq!(published.result.repositories.len(), 4);
    // Vacuity: the preparation really restored and cloned; `web` is pinned by
    // the snapshot to the commits before the tips, `cli` is at the tips.
    for (id, expected) in [
        ("lib", &ws.parents["lib"]),
        ("util", &ws.parents["util"]),
        ("app", &ws.parents["app"]),
        ("tool", &ws.tips["tool"]),
    ] {
        let repository = planned.plan.repository(id).expect(id);
        assert_eq!(&repository.commit, expected, "{id}");
    }

    let after = host_state(&ws);
    assert_eq!(
        host_state_changes(&before, &after),
        Vec::<&str>::new(),
        "preparation changed the developer's host state ({})",
        log.path().display()
    );

    // Vacuity guard: the same probe sees `repro sync` in the developer's
    // workspace, so an adapter that wrote there could not hide.
    ws.commit("lib", "lib third\n");
    ws.repro_in(&ws.dev.clone(), &["sync"]);
    let synced = host_state(&ws);
    let changes = host_state_changes(&after, &synced);
    log.line(format!("repro sync changed: {changes:?}"));
    assert!(
        changes.contains(&"pool refs"),
        "the probe must see `repro sync` update the pool's refs: {changes:?}"
    );
}

/// `plan` reports each repository's `track` as the branch its repo fragment
/// declares, one branch, and nothing when the report carries none (that case
/// is the unit test `track_is_the_declared_branch_or_nothing`: a fragment
/// always resolves a mainline).
/// @tag wa2b
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2b_reprobuild_track_is_fragment_branch() {
    let mut log = TestLog::new("e2e_wa2b_reprobuild_track_is_fragment_branch");
    let ws = ReprobuildWorkspace::build_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    ws.apply_process_environment();
    let preparer = preparer(adapter(&ws, json!({})), &work_dir(&ws, "track"));
    let snapshot = preparer.resolve(&source(&ws)).await.expect("resolve");
    let projects = vec!["web".to_string(), "cli".to_string()];
    let planned = preparer.plan(&snapshot, &projects, None).await.expect("plan");
    let tracked: BTreeMap<&str, &[String]> = planned
        .plan
        .repositories
        .iter()
        .map(|r| (r.id.as_str(), r.track.as_slice()))
        .collect();
    log.line(format!("{tracked:?}"));
    // The declared branches differ per repository and from the remote's HEAD
    // (`main`), so only the fragment can have given them.
    for (name, branch) in REPOSITORIES {
        assert_eq!(tracked[name], [branch.to_string()], "{name}");
    }
    assert_eq!(tracked.len(), 4, "vacuity: every member was planned");
}

/// A project pinned through `pins` is materialized at the commits the lock
/// source gives, not the tips; a project not named is at the tips; and a
/// lock source `repro ws restore` refuses fails `resolve`.
/// @tag wa2b
/// @tag materializer
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2b_reprobuild_pins_follow_the_lock_source() {
    let mut log = TestLog::new("e2e_wa2b_reprobuild_pins_follow_the_lock_source");
    let ws = ReprobuildWorkspace::build_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    ws.apply_process_environment();

    let pinned = preparer(
        adapter(&ws, json!({"pins": {"web": {"snapshot": "rel"}}})),
        &work_dir(&ws, "pinned"),
    );
    let snapshot = pinned.resolve(&source(&ws)).await.expect("resolve");
    let planned = pinned.plan(&snapshot, &["web".to_string()], None).await.expect("plan");
    for id in ["lib", "util", "app"] {
        assert_eq!(
            planned.plan.repository(id).expect(id).commit,
            ws.parents[id],
            "{id} is at the snapshot's pin"
        );
        assert_ne!(
            ws.parents[id], ws.tips[id],
            "vacuity: the pin is not the tip"
        );
    }

    // A snapshot of another name does not exist: restore refuses, resolve fails.
    let missing = preparer(
        adapter(&ws, json!({"pins": {"web": {"snapshot": "nope"}}})),
        &work_dir(&ws, "missing"),
    );
    let error = missing.resolve(&source(&ws)).await.expect_err("a missing snapshot");
    log.line(error.to_string());
    assert!(error.to_string().contains("restore"), "{error}");

    // Pins for a project the metadata does not define are a configuration error.
    let unknown = preparer(
        adapter(&ws, json!({"pins": {"mobile": {"snapshot": "rel"}}})),
        &work_dir(&ws, "unknown"),
    );
    let error = unknown.resolve(&source(&ws)).await.expect_err("an unknown project");
    assert!(error.to_string().contains("mobile"), "{error}");
}
