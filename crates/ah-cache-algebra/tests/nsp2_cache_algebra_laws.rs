// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2: the cache algebra's laws, as property tests over generated
//! repository sets, revisions and configurations
//! (`specs/Named-Starting-Points.md` § "Cache algebra" → "Laws").
//!
//! No mocks: the backends are the shipped reference backends over a store on
//! the real filesystem, building a workspace of real directories with the
//! synthetic builder (which copies each repository's sources into its outputs,
//! so contents differ exactly when inputs do) or, for the whole-workspace
//! default backend, running a real recipe command.

mod common;

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::adapter::handle;
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use common::{Workspace, revision};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// A deterministic shuffle driven by `seed` (a small LCG), so a failing case
/// replays exactly.
fn shuffle<T>(items: &mut [T], mut seed: u64) {
    for i in (1..items.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let j = (seed >> 33) as usize % (i + 1);
        items.swap(i, j);
    }
}

/// The seed the property tests run with unless `PROPTEST_RNG_SEED` names
/// another.
const NSP2_SEED: u64 = 0x4e53_5032;

/// The runner configuration: a fixed seed, so every run generates the same
/// cases (the vacuity guards below always hold or always fail) and a failure
/// replays exactly; `PROPTEST_RNG_SEED`, which proptest reads in
/// `Config::default`, overrides it to explore other cases.
fn runner_config(cases: u32) -> Config {
    let defaults = Config::default();
    let rng_seed = if std::env::var_os("PROPTEST_RNG_SEED").is_some() {
        defaults.rng_seed
    } else {
        RngSeed::Fixed(NSP2_SEED)
    };
    Config {
        cases,
        failure_persistence: None,
        rng_seed,
        ..defaults
    }
}

fn configuration(index: u8) -> Value {
    match index % 3 {
        0 => serde_json::json!({ "profile": "debug" }),
        1 => serde_json::json!({ "profile": "release", "features": ["fast"] }),
        _ => serde_json::json!({ "profile": "release", "features": ["fast", "simd"] }),
    }
}

/// Property test over generated repository sets and revisions with the
/// composable reference backend: combining in any order and grouping gives
/// the same identity; producing over a selection equals combining the
/// per-repository productions; contracting a combined artifact equals
/// producing over the remaining selection.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_cache_algebra_laws_composable_backend() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 6);
    let backend = StoreBackend::composable(dir.path().join("store"), Box::new(SyntheticBuilder))
        .expect("backend");
    assert_eq!(
        backend.describe().expect("describe").mode,
        CacheMode::Composable
    );

    // Vacuity accounting across every generated case.
    let sizes = RefCell::new(BTreeMap::<&'static str, usize>::new());
    let identities = RefCell::new(BTreeSet::<String>::new());
    let regroupings = RefCell::new(0usize);
    let contractions = RefCell::new(0usize);

    let ids = workspace.ids.clone();
    let strategy = (
        proptest::sample::subsequence(ids.clone(), 1..=ids.len()),
        proptest::collection::vec(0u64..3, ids.len()),
        any::<u8>(),
        any::<u64>(),
        any::<u64>(),
        any::<u64>(),
    );
    let mut runner = TestRunner::new(runner_config(48));
    let result = runner.run(
        &strategy,
        |(selection, revisions, config, order_seed, group_seed, exclude_seed)| {
            let selection: Vec<&str> = selection.iter().map(String::as_str).collect();
            let revision_of = |id: &str| {
                let index: usize = id[1..].parse().expect("rN");
                revision(revisions[index] * 10 + index as u64 + 1)
            };
            let configuration = configuration(config);
            *sizes
                .borrow_mut()
                .entry(match selection.len() {
                    1 => "one",
                    2 => "two",
                    _ => "several",
                })
                .or_default() += 1;

            // Per-repository productions.
            let parts: Vec<Artifact> = selection
                .iter()
                .map(|id| {
                    backend
                        .produce(workspace.params(&[id], &revision_of, configuration.clone()))
                        .expect("produce one repository")
                })
                .collect();
            for part in &parts {
                identities.borrow_mut().insert(part.identity.clone());
            }
            let combine = |artifacts: Vec<String>| {
                backend.combine(CombineParams { artifacts }).expect("combine")
            };
            let canonical = {
                let mut sorted: Vec<String> = parts.iter().map(|p| p.identity.clone()).collect();
                sorted.sort();
                combine(sorted)
            };

            // Law 1: any order and any grouping give the same identity.
            let mut order: Vec<String> = parts.iter().map(|p| p.identity.clone()).collect();
            shuffle(&mut order, order_seed);
            let reordered = combine(order.clone());
            prop_assert_eq!(
                &reordered.identity,
                &canonical.identity,
                "order {:?}",
                order
            );
            prop_assert_eq!(&reordered.content_digest, &canonical.content_digest);
            // A random grouping: repeatedly combine a random adjacent pair.
            let mut groups = order;
            let mut seed = group_seed;
            while groups.len() > 1 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let at = (seed >> 33) as usize % (groups.len() - 1);
                let pair = combine(vec![groups[at].clone(), groups[at + 1].clone()]);
                groups.splice(at..at + 2, [pair.identity]);
                *regroupings.borrow_mut() += 1;
            }
            prop_assert_eq!(
                &groups[0],
                &canonical.identity,
                "grouping changed the identity"
            );

            // Law 2: producing over the selection equals combining the
            // per-repository productions.
            let produced = backend
                .produce(workspace.params(&selection, &revision_of, configuration.clone()))
                .expect("produce the selection");
            prop_assert_eq!(&produced.identity, &canonical.identity);
            prop_assert_eq!(&produced.content_digest, &canonical.content_digest);
            prop_assert_eq!(&produced.parents, &canonical.parents);
            prop_assert_eq!(
                produced.members.keys().map(String::as_str).collect::<Vec<_>>(),
                {
                    let mut sorted = selection.clone();
                    sorted.sort();
                    sorted
                }
            );

            // Law 3: contracting a combined artifact equals producing over the
            // remaining selection.
            if selection.len() >= 2 {
                let mut excluded: Vec<&str> = selection
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| (exclude_seed >> (i % 64)) & 1 == 1)
                    .map(|(_, id)| *id)
                    .collect();
                if excluded.is_empty() {
                    excluded.push(selection[0]);
                }
                if excluded.len() == selection.len() {
                    excluded.pop();
                }
                let remaining: Vec<&str> =
                    selection.iter().copied().filter(|id| !excluded.contains(id)).collect();
                let contracted = match backend
                    .contract(ContractParams {
                        artifact: reordered.identity.clone(),
                        excluded: excluded.iter().map(|id| id.to_string()).collect(),
                        paths: None,
                    })
                    .expect("contract")
                {
                    ContractOutcome::Contracted { artifact } => artifact,
                    ContractOutcome::Rebuild { reason } => {
                        return Err(TestCaseError::fail(format!("rebuild: {reason}")));
                    }
                };
                let expected = backend
                    .produce(workspace.params(&remaining, &revision_of, configuration.clone()))
                    .expect("produce the remaining selection");
                prop_assert_eq!(&contracted.identity, &expected.identity);
                prop_assert_eq!(&contracted.content_digest, &expected.content_digest);
                for id in &excluded {
                    prop_assert!(!contracted.members.contains_key(*id));
                }
                *contractions.borrow_mut() += 1;
            }
            Ok(())
        },
    );
    if let Err(error) = result {
        panic!("{error}");
    }

    // Vacuity guard: selections of one, two and several repositories were
    // generated, artifacts were not all identical, and the grouping and
    // contraction laws were exercised.
    let sizes = sizes.into_inner();
    for bucket in ["one", "two", "several"] {
        assert!(
            sizes.get(bucket).copied().unwrap_or(0) > 0,
            "no selection of {bucket} repositories was generated: {sizes:?}"
        );
    }
    let identities = identities.into_inner();
    assert!(
        identities.len() >= 10,
        "only {} distinct per-repository artifacts were generated",
        identities.len()
    );
    assert!(regroupings.into_inner() > 0 && contractions.into_inner() > 0);
}

/// Property test. Changing any repository revision, the build configuration
/// (including a compile-time feature set), the toolchain identity or the
/// tenant changes the artifact identity; changing only an incidental path
/// does not. Both shipped backends.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_identity_changes_with_every_semantic_input() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 4);
    let backends = [
        StoreBackend::composable(dir.path().join("composable"), Box::new(SyntheticBuilder))
            .expect("composable"),
        StoreBackend::whole_workspace(dir.path().join("whole"), Box::new(SyntheticBuilder))
            .expect("whole"),
    ];
    let checked = RefCell::new(BTreeMap::<&'static str, usize>::new());
    let ids = workspace.ids.clone();
    let strategy = (
        proptest::sample::subsequence(ids.clone(), 1..=ids.len()),
        proptest::collection::vec(0u64..1000, ids.len()),
        proptest::collection::btree_set("[a-z]{1,6}", 0..4),
        "[a-z]{1,6}",
        any::<u8>(),
    );
    let mut runner = TestRunner::new(runner_config(32));
    let result = runner.run(
        &strategy,
        |(selection, revisions, features, new_feature, pick)| {
            let selection: Vec<&str> = selection.iter().map(String::as_str).collect();
            let revision_of = |id: &str| {
                let index: usize = id[1..].parse().expect("rN");
                revision(revisions[index] + 1)
            };
            let features: Vec<String> = features.into_iter().collect();
            let base_configuration =
                serde_json::json!({ "profile": "debug", "features": features });
            let base = workspace.params(&selection, &revision_of, base_configuration);
            let changed_repository = selection[pick as usize % selection.len()];

            // Each semantic variation, and the incidental one.
            let mut semantic: Vec<(&'static str, ProduceParams)> = Vec::new();
            let mut variant = base.clone();
            let member = variant.members.get_mut(changed_repository).expect("member");
            member.revision = format!("{}f", &member.revision[1..]);
            semantic.push(("revision", variant));
            let mut variant = base.clone();
            let mut more = features.clone();
            if !more.contains(&new_feature) {
                more.push(new_feature.clone());
            } else {
                more.retain(|f| f != &new_feature);
            }
            variant.configuration.insert("features".into(), serde_json::json!(more));
            semantic.push(("feature set", variant));
            let mut variant = base.clone();
            variant.configuration.insert("profile".into(), Value::from("release"));
            semantic.push(("configuration", variant));
            let mut variant = base.clone();
            variant.toolchain.insert("rustc".into(), "1.95.0".into());
            semantic.push(("toolchain", variant));
            let mut variant = base.clone();
            variant.tenant = "org-b".into();
            semantic.push(("tenant", variant));
            let mut relocated = base.clone();
            relocated.workspace_root = workspace.relocated.display().to_string();

            for backend in &backends {
                let mode = backend.mode();
                let original = backend.produce(base.clone()).expect("produce");
                let again = backend.produce(base.clone()).expect("produce again");
                prop_assert_eq!(
                    &original.identity,
                    &again.identity,
                    "{} is not stable",
                    mode
                );
                for (input, params) in &semantic {
                    let varied = backend.produce(params.clone()).expect("produce a variant");
                    prop_assert_ne!(
                        &varied.identity,
                        &original.identity,
                        "{}: changing the {} did not change the identity",
                        mode,
                        input
                    );
                    *checked.borrow_mut().entry(input).or_default() += 1;
                }
                let moved = backend.produce(relocated.clone()).expect("produce relocated");
                prop_assert_eq!(
                    &moved.identity,
                    &original.identity,
                    "{}: relocating the workspace changed the identity",
                    mode
                );
                prop_assert_eq!(&moved.content_digest, &original.content_digest);
                *checked.borrow_mut().entry("incidental path").or_default() += 1;
            }
            Ok(())
        },
    );
    if let Err(error) = result {
        panic!("{error}");
    }
    // Vacuity guard: every input was varied for both backends in every case.
    let checked = checked.into_inner();
    for input in [
        "revision",
        "feature set",
        "configuration",
        "toolchain",
        "tenant",
        "incidental path",
    ] {
        assert_eq!(
            checked.get(input).copied(),
            Some(64),
            "{input}: {checked:?}"
        );
    }
}

/// The default backend reports mode whole-workspace, refuses `combine` with a
/// stable error, and answers `contract` with rebuild; the composable reference
/// backend combines the same inputs.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_whole_workspace_backend_has_no_combine() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 2);
    // The default backend, building with a real recipe command.
    let default = StoreBackend::default_backend(dir.path().join("default")).expect("default");
    let description = default.describe().expect("describe");
    assert_eq!(description.mode, CacheMode::WholeWorkspace);
    assert_eq!(description.protocol_versions, vec![PROTOCOL_VERSION]);
    let recipe = serde_json::json!({
        "commands": [["sh", "-c", "printf built > built.txt"]],
        "environment": { "LC_ALL": "C" }
    });
    let at = |_: &str| revision(7);
    let a = default
        .produce(workspace.params(&["r0"], &at, recipe.clone()))
        .expect("produce r0");
    let b = default
        .produce(workspace.params(&["r1"], &at, recipe.clone()))
        .expect("produce r1");
    let both = default
        .produce(workspace.params(&["r0", "r1"], &at, recipe.clone()))
        .expect("r0 and r1");
    // The recipe ran: its output is in the artifact.
    let built = default.store().entry_outputs(&a.identity).join("built.txt");
    assert_eq!(std::fs::read_to_string(&built).expect("built.txt"), "built");
    assert!(a.parents.is_empty() && both.parents.is_empty());

    // combine is refused with the stable code and message, in-process and
    // on the wire, for any number of artifacts.
    for artifacts in [
        vec![a.identity.clone(), b.identity.clone()],
        vec![a.identity.clone()],
    ] {
        let error = default
            .combine(CombineParams {
                artifacts: artifacts.clone(),
            })
            .expect_err("combine on a whole-workspace backend");
        assert_eq!(error.code, ErrorCode::NotComposable);
        assert_eq!(
            error.message,
            "a whole-workspace backend has no combine: produce over the exact selection"
        );
        let request = serde_json::json!({
            "protocol_version": 1, "operation": "combine", "params": { "artifacts": artifacts }
        });
        let (response, success) = handle(&default, &request.to_string());
        assert!(!success);
        assert_eq!(response["error"]["code"], "not-composable");
        assert_eq!(response["operation"], "combine");
    }

    // contract answers rebuild, whatever is excluded.
    for excluded in [vec!["r1".to_string()], vec![], vec!["r0".to_string()]] {
        match default
            .contract(ContractParams {
                artifact: both.identity.clone(),
                excluded: excluded.clone(),
                paths: None,
            })
            .expect("contract")
        {
            ContractOutcome::Rebuild { reason } => assert!(!reason.is_empty()),
            other => panic!("contract excluding {excluded:?} answered {other:?}"),
        }
    }
    // An exact selection is one artifact: producing it again reuses it.
    let again = default
        .produce(workspace.params(&["r0", "r1"], &at, recipe.clone()))
        .expect("again");
    assert_eq!(again.identity, both.identity);
    assert_ne!(both.identity, a.identity);

    // Negative control: the composable reference backend combines the same
    // inputs, and the combination is the production over both.
    let composable =
        StoreBackend::composable(dir.path().join("composable"), Box::new(SyntheticBuilder))
            .expect("composable");
    let ca = composable.produce(workspace.params(&["r0"], &at, recipe.clone())).expect("r0");
    let cb = composable.produce(workspace.params(&["r1"], &at, recipe.clone())).expect("r1");
    let combined = composable
        .combine(CombineParams {
            artifacts: vec![ca.identity.clone(), cb.identity.clone()],
        })
        .expect("the composable backend combines");
    assert_eq!(
        combined.members.keys().collect::<Vec<_>>(),
        vec!["r0", "r1"],
        "the combination covers both"
    );
    let produced = composable.produce(workspace.params(&["r0", "r1"], &at, recipe)).expect("both");
    assert_eq!(produced.identity, combined.identity);
}
