// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2: the conformance suite accepts the shipped backends and rejects the
//! standing set of deliberately broken ones, each naming the law it breaks
//! (`specs/Named-Starting-Points.md` § "Cache algebra" → "Conformance
//! suite").
//!
//! No mocks. The broken backends are the shipped composable reference
//! backend with one [`Fault`] each (a single rule changed); the correct
//! backends run in-process and as real backend processes
//! (`ah-cache-reference-backend`, built by Cargo for this test), all over
//! stores and a fixture on the real filesystem.

mod common;

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::conformance::{
    CheckOutcome, ConformanceFixture, ConformanceReport, InProcessFactory, ProcessFactory, checks,
    run,
};
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{Fault, StoreBackend, SyntheticBuilder};
use common::{Workspace, revision};
use std::collections::BTreeSet;
use std::path::Path;

fn composable(store: &Path, fault: Option<Fault>) -> Result<StoreBackend, ProtocolError> {
    Ok(StoreBackend::composable(store, Box::new(SyntheticBuilder))?.with_fault(fault))
}

/// The checks that ran and failed.
fn failed(report: &ConformanceReport) -> BTreeSet<&'static str> {
    report
        .checks
        .iter()
        .filter(|check| matches!(check.outcome, CheckOutcome::Failed(_)))
        .map(|check| check.name)
        .collect()
}

/// The checks that could not run because a check they depend on failed.
fn not_run(report: &ConformanceReport) -> BTreeSet<&'static str> {
    report
        .checks
        .iter()
        .filter(|check| matches!(check.outcome, CheckOutcome::NotRun(_)))
        .map(|check| check.name)
        .collect()
}

fn summary(report: &ConformanceReport) -> String {
    report
        .checks
        .iter()
        .map(|check| format!("{}: {:?}", check.name, check.outcome))
        .collect::<Vec<_>>()
        .join("\n")
}

fn suite(factory: &dyn ah_cache_algebra::conformance::BackendFactory) -> ConformanceReport {
    let dir = tempfile::tempdir().expect("dir");
    let fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).expect("fixture");
    run(factory, &fixture, &dir.path().join("suite"))
}

/// The broken backends (order-dependent `combine`; a `contract` that keeps
/// the excluded repository's cache; an identity that omits the
/// configuration; an `export` that includes artifacts not asked for; a cut
/// to `paths` that keeps every directory; an `inspect` that skips the
/// digest; an `export` that answers `delivery` with a plain bundle) each
/// fail with the name of their own violated law, and the correct reference
/// backends pass the same suite.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_conformance_suite_rejects_broken_backends() {
    // Negative control: the correct backends pass, in-process and as
    // backend processes.
    let correct = suite(&InProcessFactory(|store: &Path| composable(store, None)));
    assert!(
        correct.passed(),
        "the composable reference backend fails:\n{}",
        summary(&correct)
    );
    assert_eq!(
        correct.checks.len(),
        checks::expected(CacheMode::Composable, SCHEMA_VERSION, true).len()
    );
    assert_eq!(correct.checks.len(), 19, "every law of revision 3");
    let whole = suite(&InProcessFactory(|store: &Path| {
        StoreBackend::whole_workspace(store, Box::new(SyntheticBuilder))
    }));
    assert!(
        whole.passed(),
        "the whole-workspace backend fails:\n{}",
        summary(&whole)
    );
    let default = suite(&InProcessFactory(|store: &Path| {
        StoreBackend::default_backend(store)
    }));
    assert!(
        default.passed(),
        "the default backend fails:\n{}",
        summary(&default)
    );
    assert_eq!(
        default.backend.as_ref().map(|backend| backend.mode),
        Some(CacheMode::WholeWorkspace)
    );
    let program = env!("CARGO_BIN_EXE_ah-cache-reference-backend").to_string();
    for mode in ["composable", "whole-workspace"] {
        let report = suite(&ProcessFactory {
            argv: vec![
                program.clone(),
                "--store".into(),
                "{store}".into(),
                "--mode".into(),
                mode.into(),
            ],
        });
        assert!(
            report.passed(),
            "the {mode} backend process fails:\n{}",
            summary(&report)
        );
    }

    // Each broken backend fails, naming its own law. The identity fault
    // breaks the laws that depend on telling two configurations apart, as a
    // consequence of the one rule it changes.
    // The contraction law's content scan transports the artifact, so with
    // the export fault it is reported as not run (its identity part passed),
    // as is the content scan of a cut to paths.
    let expected: [(Fault, &[&str], &[&str]); 7] = [
        (
            Fault::OrderDependentCombine,
            &[checks::COMBINE_ORDER_INDEPENDENT],
            &[],
        ),
        (
            Fault::ContractKeepsExcluded,
            &[checks::CONTRACT_EQUALS_PRODUCE],
            &[],
        ),
        (
            Fault::IdentityOmitsConfiguration,
            &[
                checks::IDENTITY_SEMANTIC,
                checks::COMPATIBLE_EXPLAINS,
                checks::COMBINE_REFUSES_INCOMPATIBLE,
            ],
            &[],
        ),
        (
            Fault::ExportIncludesUnrequested,
            &[checks::EXPORT_EXACT],
            &[
                checks::CONTRACT_EQUALS_PRODUCE,
                checks::CONTRACT_PATHS_CONTENT,
            ],
        ),
        (
            Fault::PathsCutKeepsEverything,
            &[checks::CONTRACT_PATHS_CONTENT],
            &[],
        ),
        (Fault::InspectSkipsDigest, &[checks::INSPECT_VERIFIES], &[]),
        (
            Fault::DeliveryAnswersPlainBundle,
            &[checks::EXPORT_DELIVERY],
            &[],
        ),
    ];
    for (fault, laws, dependents) in expected {
        let report = suite(&InProcessFactory(move |store: &Path| {
            composable(store, Some(fault))
        }));
        assert!(!report.passed(), "{fault:?} passed the suite");
        assert_eq!(
            failed(&report),
            laws.iter().copied().collect::<BTreeSet<_>>(),
            "{fault:?} failed other laws than its own:\n{}",
            summary(&report)
        );
        assert_eq!(
            not_run(&report),
            dependents.iter().copied().collect::<BTreeSet<_>>(),
            "{fault:?}:\n{}",
            summary(&report)
        );
        for law in laws {
            assert!(
                matches!(report.outcome(law), Some(CheckOutcome::Failed(reason)) if !reason.is_empty()),
                "{fault:?}: {law} is not failed with a reason"
            );
        }
    }
    // The same rejection through a backend process.
    let report = suite(&ProcessFactory {
        argv: vec![
            program,
            "--store".into(),
            "{store}".into(),
            "--mode".into(),
            "composable".into(),
            "--fault".into(),
            Fault::OrderDependentCombine.as_str().into(),
        ],
    });
    assert_eq!(
        failed(&report),
        BTreeSet::from([checks::COMBINE_ORDER_INDEPENDENT]),
        "{}",
        summary(&report)
    );

    // Vacuity guard: each broken backend differs from the correct one only in
    // its named fault. Both run side by side over one workspace.
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 3);
    let at = |_: &str| revision(5);
    let config = serde_json::json!({ "profile": "debug", "features": ["fast"] });
    let params = |ids: &[&str]| workspace.params(ids, &at, config.clone());
    let pair = |fault: Fault| {
        let name = fault.as_str();
        (
            composable(&dir.path().join(format!("{name}-correct")), None).expect("correct"),
            composable(&dir.path().join(format!("{name}-broken")), Some(fault)).expect("broken"),
        )
    };
    let produce_all = |backend: &StoreBackend| -> Vec<Artifact> {
        ["r0", "r1", "r2"]
            .iter()
            .map(|id| backend.produce(params(&[id])).expect("produce"))
            .collect()
    };
    let combine = |backend: &StoreBackend, artifacts: &[&Artifact]| {
        backend
            .combine(CombineParams {
                artifacts: artifacts.iter().map(|a| a.identity.clone()).collect(),
            })
            .expect("combine")
    };
    let sorted = |artifacts: &[Artifact]| -> Vec<Artifact> {
        let mut sorted = artifacts.to_vec();
        sorted.sort_by(|a, b| a.identity.cmp(&b.identity));
        sorted
    };

    // Order-dependent combine: production, and combination in the canonical
    // order, are the correct backend's; only another order differs.
    let (good, bad) = pair(Fault::OrderDependentCombine);
    let (good_parts, bad_parts) = (sorted(&produce_all(&good)), sorted(&produce_all(&bad)));
    assert_eq!(good_parts, bad_parts);
    assert_eq!(
        good.produce(params(&["r0", "r1", "r2"])),
        bad.produce(params(&["r0", "r1", "r2"]))
    );
    let canonical: Vec<&Artifact> = good_parts.iter().collect();
    let reversed: Vec<&Artifact> = good_parts.iter().rev().collect();
    assert_eq!(combine(&good, &canonical), combine(&bad, &canonical));
    assert_eq!(
        combine(&good, &reversed).identity,
        combine(&good, &canonical).identity
    );
    assert_ne!(
        combine(&bad, &reversed).identity,
        combine(&bad, &canonical).identity
    );

    // Contract keeps excluded: production and combination agree; only the
    // contraction differs.
    let (good, bad) = pair(Fault::ContractKeepsExcluded);
    assert_eq!(sorted(&produce_all(&good)), sorted(&produce_all(&bad)));
    let whole_good = good.produce(params(&["r0", "r1", "r2"])).expect("produce");
    assert_eq!(
        Ok(whole_good.clone()),
        bad.produce(params(&["r0", "r1", "r2"]))
    );
    let contract = |backend: &StoreBackend| {
        backend
            .contract(ContractParams {
                artifact: whole_good.identity.clone(),
                excluded: vec!["r2".into()],
                paths: None,
            })
            .expect("contract")
    };
    let empty_contract = |backend: &StoreBackend| {
        backend
            .contract(ContractParams {
                artifact: whole_good.identity.clone(),
                excluded: vec![],
                paths: None,
            })
            .expect("contract nothing")
    };
    assert_eq!(empty_contract(&good), empty_contract(&bad));
    assert_ne!(contract(&good), contract(&bad));

    // Identity omits configuration: the broken backend's identities are the
    // correct backend's identities of the same inputs with an empty
    // configuration, and its contents are the correct contents.
    let (good, bad) = pair(Fault::IdentityOmitsConfiguration);
    let broken = bad.produce(params(&["r0"])).expect("broken produce");
    let right = good.produce(params(&["r0"])).expect("correct produce");
    let unconfigured = good
        .produce(workspace.params(&["r0"], &at, serde_json::json!({})))
        .expect("correct produce without configuration");
    assert_eq!(broken.content_digest, right.content_digest);
    assert_eq!(broken.members, right.members);
    assert_eq!(broken.identity, unconfigured.identity);
    assert_ne!(broken.identity, right.identity);

    // Export includes unrequested: with only the requested artifact in the
    // store the bundles are byte-identical; with another there, only the
    // broken bundle grows.
    let (good, bad) = pair(Fault::ExportIncludesUnrequested);
    let (good_a, bad_a) = (
        good.produce(params(&["r0"])).expect("produce"),
        bad.produce(params(&["r0"])).expect("produce"),
    );
    assert_eq!(good_a, bad_a);
    let export = |backend: &StoreBackend, name: &str| {
        let destination = dir.path().join(name);
        let result = backend
            .export(ExportParams {
                artifacts: vec![good_a.identity.clone()],
                destination: destination.display().to_string(),
                delivery: None,
            })
            .expect("export");
        (result, std::fs::read(&destination).expect("bundle"))
    };
    let (good_export, good_bytes) = export(&good, "good-1.bundle");
    let (bad_export, bad_bytes) = export(&bad, "bad-1.bundle");
    assert_eq!(good_bytes, bad_bytes);
    assert_eq!(good_export.digest, bad_export.digest);
    good.produce(params(&["r1"])).expect("produce");
    bad.produce(params(&["r1"])).expect("produce");
    let (good_export, _) = export(&good, "good-2.bundle");
    let (bad_export, _) = export(&bad, "bad-2.bundle");
    assert_eq!(good_export.artifacts, vec![good_a.identity.clone()]);
    assert_eq!(bad_export.artifacts.len(), 2);
}
