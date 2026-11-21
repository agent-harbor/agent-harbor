// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP8 end-to-end: the Reprobuild cache backend against the cache algebra
//! conformance suite, and the declaration of which projects may be
//! composable (`specs/Named-Starting-Points.md` § "The Reprobuild backend").
//!
//! Everything is real: a `repro` built from Reprobuild's `agents` revision
//! (`AH_TEST_REPRO`, or the dev shell's pinned one), real Git repositories
//! that are real Reprobuild projects (a build file, a C library, the `zig`
//! toolchain Reprobuild realizes into its store root), real builds of them
//! (`repro build`), real key documents (`repro cache key`, `explain`,
//! `sharing`) and the backend as a process speaking the wire form, driven by
//! the suite one request per process. The conformance suite is the suite
//! `ah-cache-algebra` ships, unchanged.
//!
//! # Mocks
//!
//! None. No stub backend, no recorded `repro` output, no fake builder: a
//! test that passes here has run `repro` on every request. (The fixtures are
//! small projects written by the test, which is a fixture, not a mock.)
//!
//! macOS only: the milestone's host (`:requires: os.macos`). Reprobuild's
//! own measurement of what a second checkout is served on macOS is
//! `Cache-Sharing-And-Bundles.milestones.org/RBC6`; this backend does not
//! depend on a record travelling between checkouts, only on the keys being
//! path-independent, which `repro cache key` shows.

#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use ah_cache_algebra::conformance::{CheckOutcome, ConformanceReport, ProcessFactory, checks, run};
use ah_cache_algebra::protocol::{CacheMode, SCHEMA_VERSION};
use ah_reprobuild_cache::declaration::{DeclarationWork, declare_cache_mode};
use ah_reprobuild_cache::repro::ReproCli;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use support::{TestLog, repro_program, shared_repro_store, suite_fixture};

/// The backend as a process: `serve` over `{store}` in `mode`.
fn backend_argv(mode: &str, repro: &str) -> Vec<String> {
    vec![
        env!("CARGO_BIN_EXE_ah-reprobuild-cache-backend").to_string(),
        "serve".to_string(),
        "--store".to_string(),
        "{store}".to_string(),
        "--mode".to_string(),
        mode.to_string(),
        "--repro".to_string(),
        repro.to_string(),
        "--repro-store-root".to_string(),
        shared_repro_store().display().to_string(),
    ]
}

fn report_text(report: &ConformanceReport) -> String {
    let mut text = String::new();
    if let Some(backend) = &report.backend {
        text.push_str(&format!(
            "backend {} {} ({})\n",
            backend.name, backend.version, backend.mode
        ));
    }
    for check in &report.checks {
        match &check.outcome {
            CheckOutcome::Passed => text.push_str(&format!("PASS {}\n", check.name)),
            CheckOutcome::Failed(reason) => {
                text.push_str(&format!("FAIL {}: {reason}\n", check.name))
            }
            CheckOutcome::NotRun(reason) => {
                text.push_str(&format!("NOT RUN {}: {reason}\n", check.name))
            }
        }
    }
    text
}

fn scratch(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("scratch directory")
}

fn cli(repro: &str) -> ReproCli {
    ReproCli::new(repro, &shared_repro_store()).expect("repro")
}

/// Every file named `name` below `dir`.
fn find(dir: &Path, name: &str, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            find(&path, name, found);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
            found.push(path);
        }
    }
}

/// What shows the suite ran real `repro` actions: per repository, the build
/// report `repro build` wrote in each of the backend's working copies lists
/// the repository's compile and archive actions, and the stored entries
/// carry a key document with a 64-hex weak key for each. `places` is how many
/// working copies (layouts) the suite built each repository in: the suite
/// builds the relocated layout for the selection of its first two
/// repositories only (`identity-ignores-incidental-paths`).
fn assert_real_repro_actions(store: &Path, ids: &[&str], places: &[usize], log: &mut TestLog) {
    for (id, places) in ids.iter().zip(places) {
        let mut reports = Vec::new();
        find(&store.join("work"), "ah-build-report.json", &mut reports);
        let mut of_id: Vec<(PathBuf, serde_json::Value)> = reports
            .into_iter()
            .filter(|path| path.components().any(|c| c.as_os_str() == *id))
            .map(|path| {
                let text = std::fs::read_to_string(&path).expect("report");
                (path, serde_json::from_str(&text).expect("report is JSON"))
            })
            .collect();
        of_id.retain(|(path, _)| {
            path.parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                == Some(*id)
        });
        assert_eq!(
            of_id.len(),
            *places,
            "vacuity: {id} was built by repro in {places} places: {of_id:?}"
        );
        for (path, report) in &of_id {
            let actions: BTreeMap<String, bool> = report["actions"]
                .as_array()
                .expect("actions")
                .iter()
                .map(|a| {
                    (
                        a["id"].as_str().unwrap_or_default().to_string(),
                        a["launched"].as_bool().unwrap_or(false),
                    )
                })
                .collect();
            log.line(format!("{}: {actions:?}", path.display()));
            for action in [format!("{id}-compile"), format!("{id}-archive")] {
                assert!(
                    actions.contains_key(&action),
                    "{} lists no action {action}: {actions:?}",
                    path.display()
                );
            }
            assert!(
                actions.values().any(|launched| *launched),
                "{} ran no action (nothing was built by repro): {actions:?}",
                path.display()
            );
        }
        let mut keys = Vec::new();
        find(
            &store.join("entries"),
            &format!("{id}-compile.json"),
            &mut keys,
        );
        assert!(
            !keys.is_empty(),
            "vacuity: no entry holds a key document of {id}"
        );
        for key in keys {
            let document: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&key).expect("key")).expect("JSON");
            let weak = document["weak"].as_str().unwrap_or_default();
            assert!(
                weak.len() == 64 && weak.bytes().all(|b| b.is_ascii_hexdigit()),
                "{} has no weak key: {weak:?}",
                key.display()
            );
        }
    }
}

/// The NSP2 suite runs against the Reprobuild backend on a real fixture for
/// each project declared composable: every project is first declared
/// composable (Reprobuild says `per-library`, its keys are the same planned
/// in two places); then the suite's laws, contraction soundness and identity
/// properties hold, over real `repro` builds. The negative control is the
/// same suite against the whole-workspace backend, which passes its own
/// combine-free subset.
/// @tag nsp8
#[test]
fn e2e_nsp8_reprobuild_backend_passes_the_cache_algebra_conformance_suite() {
    let mut log =
        TestLog::new("e2e_nsp8_reprobuild_backend_passes_the_cache_algebra_conformance_suite");
    let repro = repro_program();
    let work = scratch("nsp8-conformance-");
    let suite = suite_fixture(work.path(), &[]);
    let ids: Vec<&str> = suite.fixture.repositories.keys().map(String::as_str).collect();

    // Each project is declared composable, by Reprobuild's own answers.
    let declared = declare_cache_mode(
        &cli(&repro),
        CacheMode::Composable,
        &suite.projects,
        &DeclarationWork {
            scratch: &work.path().join("declaration"),
        },
    );
    assert_eq!(
        declared,
        Ok(CacheMode::Composable),
        "the fixture projects are composable"
    );

    // The suite, over the composable declaration.
    let composable = run(
        &ProcessFactory {
            argv: backend_argv("composable", &repro),
        },
        &suite.fixture,
        &work.path().join("suite-composable"),
    );
    log.line(report_text(&composable));
    let expected = checks::expected(CacheMode::Composable, SCHEMA_VERSION, false);
    assert_eq!(
        composable.backend.as_ref().map(|b| (b.name.as_str(), b.mode)),
        Some(("reprobuild", CacheMode::Composable)),
        "the backend under test is the Reprobuild one"
    );
    assert_eq!(
        composable.checks.len(),
        expected.len(),
        "vacuity: the suite ran its full case count ({})\n{}",
        expected.len(),
        report_text(&composable)
    );
    assert_eq!(
        expected.len(),
        18,
        "the composable suite of revision 3 over a fixture without a path subset has eighteen \
         cases"
    );
    assert_eq!(composable.expected, expected);
    assert!(
        composable.passed(),
        "the suite fails the backend:\n{}",
        report_text(&composable)
    );
    // Vacuity guard: real repro actions, in both layouts, not a stub.
    assert_real_repro_actions(
        &work.path().join("suite-composable").join("stores").join("primary"),
        &ids,
        &[2, 2, 1],
        &mut log,
    );

    // Negative control: the whole-workspace backend passes its own subset.
    let whole = run(
        &ProcessFactory {
            argv: backend_argv("whole-workspace", &repro),
        },
        &suite.fixture,
        &work.path().join("suite-whole"),
    );
    log.line(report_text(&whole));
    assert_eq!(
        whole.checks.len(),
        checks::expected(CacheMode::WholeWorkspace, SCHEMA_VERSION, false).len(),
        "{}",
        report_text(&whole)
    );
    assert!(
        whole.passed(),
        "the whole-workspace subset fails:\n{}",
        report_text(&whole)
    );
    for combine_free in [checks::COMBINE_REFUSED_WHOLE, checks::CONTRACT_REBUILDS] {
        assert_eq!(
            whole.outcome(combine_free),
            Some(&CheckOutcome::Passed),
            "{combine_free}"
        );
    }
    assert!(
        whole.outcome(checks::COMBINE_ORDER_INDEPENDENT).is_none(),
        "the whole-workspace subset has no combine laws"
    );
}

/// A project whose cache keys are path-dependent (its build generates an
/// input that embeds its checkout path) declared composable fails the suite
/// on the identity-stability law, and the backend refuses the declaration
/// with the failing law named. Controls: a project whose keys are
/// path-independent is declared composable; whole-workspace is allowed for
/// the path-dependent one.
/// @tag nsp8
#[test]
fn e2e_nsp8_path_dependent_project_cannot_declare_composable() {
    let mut log = TestLog::new("e2e_nsp8_path_dependent_project_cannot_declare_composable");
    let repro = repro_program();
    let work = scratch("nsp8-path-dependent-");
    // `alpha` embeds its checkout path; `beta` and `gamma` do not.
    let suite = suite_fixture(work.path(), &["alpha"]);
    let cli = cli(&repro);
    let law = checks::IDENTITY_INCIDENTAL;
    assert_eq!(law, "identity-ignores-incidental-paths");

    // The declaration is refused, naming the law.
    let alpha = BTreeMap::from([("alpha".to_string(), suite.projects["alpha"].clone())]);
    let refusal = declare_cache_mode(
        &cli,
        CacheMode::Composable,
        &alpha,
        &DeclarationWork {
            scratch: &work.path().join("declaration-alpha"),
        },
    )
    .expect_err("a path-dependent project cannot be declared composable");
    log.line(format!("refusal: {refusal}"));
    assert_eq!(refusal.repository, "alpha");
    assert_eq!(refusal.law, Some(law));
    assert!(refusal.to_string().contains(law), "{refusal}");
    assert!(
        refusal.reason.contains("alpha-compile"),
        "the action is named: {}",
        refusal.reason
    );

    // The suite agrees: over the composable backend it fails that law.
    let report = run(
        &ProcessFactory {
            argv: backend_argv("composable", &repro),
        },
        &suite.fixture,
        &work.path().join("suite"),
    );
    log.line(report_text(&report));
    assert_eq!(
        report.checks.len(),
        checks::expected(CacheMode::Composable, SCHEMA_VERSION, false).len(),
        "vacuity: the suite ran its full case count\n{}",
        report_text(&report)
    );
    match report.outcome(law) {
        Some(CheckOutcome::Failed(reason)) => assert!(
            reason.contains("relocating the workspace root changed the identity"),
            "{reason}"
        ),
        other => panic!(
            "the suite must fail {law}, and said {other:?}:\n{}",
            report_text(&report)
        ),
    }
    assert!(!report.passed());

    // Negative controls: a path-independent project is declared composable,
    // and whole-workspace is always allowed.
    let beta = BTreeMap::from([("beta".to_string(), suite.projects["beta"].clone())]);
    assert_eq!(
        declare_cache_mode(
            &cli,
            CacheMode::Composable,
            &beta,
            &DeclarationWork {
                scratch: &work.path().join("declaration-beta")
            },
        ),
        Ok(CacheMode::Composable)
    );
    assert_eq!(
        declare_cache_mode(
            &cli,
            CacheMode::WholeWorkspace,
            &alpha,
            &DeclarationWork {
                scratch: &work.path().join("declaration-whole")
            },
        ),
        Ok(CacheMode::WholeWorkspace)
    );
}

/// Where Reprobuild's keys are not shareable across checkouts, the project is
/// declared whole-workspace and composable is refused, naming what
/// `repro cache sharing` says (RBC5: a typed `cargo` build is `none`, for
/// reasons the report gives per action). The same selection is allowed as
/// whole-workspace, and the project of the conformance fixture, which is
/// shareable per library, is the control.
/// @tag nsp8
#[test]
fn e2e_nsp8_cargo_project_is_declared_whole_workspace() {
    let mut log = TestLog::new("e2e_nsp8_cargo_project_is_declared_whole_workspace");
    let repro = repro_program();
    let work = scratch("nsp8-cargo-");
    let cargo = work.path().join("cargo-project");
    support::write_cargo_project(&cargo);
    let projects = BTreeMap::from([("service".to_string(), cargo.clone())]);
    let cli = cli(&repro);

    let refusal = declare_cache_mode(
        &cli,
        CacheMode::Composable,
        &projects,
        &DeclarationWork {
            scratch: &work.path().join("declaration"),
        },
    )
    .expect_err("a typed cargo build is not shareable, so not composable");
    log.line(format!("refusal: {refusal}"));
    assert_eq!(refusal.repository, "service");
    assert_eq!(refusal.law, None, "Reprobuild's answer, not a failing law");
    assert!(
        refusal.reason.contains("repro cache sharing says none"),
        "{}",
        refusal.reason
    );
    assert!(
        refusal.reason.contains("workspace"),
        "the action is named: {}",
        refusal.reason
    );
    assert_eq!(
        declare_cache_mode(
            &cli,
            CacheMode::WholeWorkspace,
            &projects,
            &DeclarationWork {
                scratch: &work.path().join("declaration-whole")
            },
        ),
        Ok(CacheMode::WholeWorkspace)
    );

    // Negative control: a project Reprobuild says is shareable per library
    // is declared composable (the conformance fixture's).
    let suite = suite_fixture(&work.path().join("suite"), &[]);
    let beta = BTreeMap::from([("beta".to_string(), suite.projects["beta"].clone())]);
    assert_eq!(
        declare_cache_mode(
            &cli,
            CacheMode::Composable,
            &beta,
            &DeclarationWork {
                scratch: &work.path().join("declaration-beta")
            },
        ),
        Ok(CacheMode::Composable)
    );
}
