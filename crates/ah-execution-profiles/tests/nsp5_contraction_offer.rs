// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP5: the selection admission offers for a launch from a named starting
//! point is the largest admissible one (`specs/Named-Starting-Points.md` §
//! "Eligibility at admission (NSP5)"; campaign milestone NSP5,
//! `test_offered_selection_is_the_largest_admissible`).
//!
//! Generated cases: a closure of one to six repositories, a random
//! dependency DAG over them, three configured accounts of the agent, and a
//! `[repo.llm-policy]` per repository (none, a set of permitted accounts, or
//! an account nobody holds). The oracle is independent of the offer's
//! search: a selection is *admissible* when it is non-empty, closed under
//! the dependency edges (computed here, not with the module's `cut_edges`),
//! and the RAR3 resolver (`resolve_session_llm_policy`, the production
//! policy decision) admits it with every other repository parked. Every
//! subset of the closure is enumerated.
//!
//! # Mocks
//!
//! None: the policy decision is the production resolver over real policy
//! layers and configured accounts.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::io::Write as _;

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_credentials::config::{
    ConfiguredAccount, GovernedRepo, RepoLlmPolicyConfig, UpstreamLlmProvider,
};
use ah_execution_profiles::contraction_offer::{OfferRefusal, OfferRepository, offer_contraction};
use ah_execution_profiles::session_policy::{RepoLlmPolicyInputs, resolve_session_llm_policy};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

const AGENT: &str = "claude";
const ACCOUNTS: [&str; 3] = ["oss", "company", "personal"];

/// The seed the property test runs with unless `PROPTEST_RNG_SEED` names
/// another.
const NSP5_SEED: u64 = 0x4e53_5035;

/// The runner configuration: a fixed seed, so every run generates the same
/// cases (the vacuity guard always holds or always fails) and a failure
/// replays exactly; `PROPTEST_RNG_SEED`, which proptest reads in
/// `Config::default`, overrides it to explore other cases (as the NSP2 law
/// tests do).
fn runner_config(cases: u32) -> Config {
    let defaults = Config::default();
    let rng_seed = if std::env::var_os("PROPTEST_RNG_SEED").is_some() {
        defaults.rng_seed
    } else {
        RngSeed::Fixed(NSP5_SEED)
    };
    Config {
        cases,
        failure_persistence: None,
        rng_seed,
        ..defaults
    }
}

/// One generated case.
#[derive(Clone, Debug)]
struct Case {
    /// `edges[j]` holds the `i < j` that repository `j` depends on.
    edges: Vec<Vec<usize>>,
    /// Per repository: `None` (no policy), or the permitted account indices
    /// (`3` is an account nobody holds).
    policies: Vec<Option<Vec<usize>>>,
}

fn id(index: usize) -> String {
    format!("r{index}")
}

fn case() -> impl Strategy<Value = Case> {
    (1usize..=6).prop_flat_map(|n| {
        let edges = (0..n).map(|j| proptest::collection::vec(any::<bool>(), j)).collect::<Vec<_>>();
        let policies = proptest::collection::vec(
            prop_oneof![
                2 => Just(None),
                5 => proptest::collection::btree_set(0usize..4, 1..=2)
                    .prop_map(|set| Some(set.into_iter().collect::<Vec<_>>())),
            ],
            n,
        );
        (edges, policies).prop_map(|(edges, policies)| Case {
            edges: edges
                .into_iter()
                .map(|row| row.iter().enumerate().filter(|(_, d)| **d).map(|(i, _)| i).collect())
                .collect(),
            policies,
        })
    })
}

fn closure(case: &Case) -> Vec<OfferRepository> {
    case.edges
        .iter()
        .enumerate()
        .map(|(j, deps)| OfferRepository {
            id: id(j),
            depends_on: deps.iter().map(|i| id(*i)).collect(),
        })
        .collect()
}

fn inputs(case: &Case) -> RepoLlmPolicyInputs {
    let workspace_repositories = case
        .policies
        .iter()
        .enumerate()
        .map(|(index, policy)| {
            let repo = GovernedRepo::new(id(index));
            match policy {
                None => repo,
                Some(accounts) => repo.with_layer(
                    ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                    RepoLlmPolicyConfig {
                        allowed_accounts: Some(
                            accounts
                                .iter()
                                .map(|a| ACCOUNTS.get(*a).copied().unwrap_or("nobody").to_string())
                                .collect(),
                        ),
                        ..RepoLlmPolicyConfig::default()
                    },
                ),
            }
        })
        .collect();
    RepoLlmPolicyInputs {
        workspace_repositories,
        configured_accounts: ACCOUNTS
            .iter()
            .map(|name| ConfiguredAccount::new(AGENT, *name, Some(UpstreamLlmProvider::Anthropic)))
            .collect(),
        ..RepoLlmPolicyInputs::default()
    }
}

/// Closed under the case's dependency edges (independent of the module).
fn closed(case: &Case, kept: &BTreeSet<usize>) -> bool {
    kept.iter().all(|j| case.edges[*j].iter().all(|i| kept.contains(i)))
}

/// The production policy decision on `kept` (everything else parked).
fn policy_admits(case: &Case, kept: &BTreeSet<usize>) -> bool {
    let mut selection = inputs(case);
    selection.parked = (0..case.edges.len()).filter(|i| !kept.contains(i)).map(id).collect();
    !kept.is_empty() && resolve_session_llm_policy(&selection, None, Some(AGENT)).is_ok()
}

fn admissible(case: &Case, kept: &BTreeSet<usize>) -> bool {
    closed(case, kept) && policy_admits(case, kept)
}

fn subsets(n: usize) -> impl Iterator<Item = BTreeSet<usize>> {
    (0u32..(1 << n)).map(move |mask| (0..n).filter(|i| mask & (1 << i) != 0).collect())
}

fn indices(ids: &[String]) -> BTreeSet<usize> {
    ids.iter().map(|id| id[1..].parse().expect("generated id")).collect()
}

#[derive(Default)]
struct Seen {
    full: usize,
    strict_subset: usize,
    none: usize,
    cut: usize,
}

fn check(case: &Case, seen: &mut Seen) -> Result<(), TestCaseError> {
    let n = case.edges.len();
    let all: BTreeSet<usize> = (0..n).collect();
    match offer_contraction(&closure(case), &inputs(case), Some(AGENT)) {
        Ok(offer) => {
            let kept = indices(&offer.remaining);
            prop_assert!(
                admissible(case, &kept),
                "the offer {kept:?} is not admissible"
            );
            prop_assert_eq!(
                indices(&offer.removed_repositories()),
                all.difference(&kept).copied().collect::<BTreeSet<_>>()
            );
            for larger in subsets(n).filter(|s| s.is_superset(&kept) && s.len() > kept.len()) {
                prop_assert!(
                    !admissible(case, &larger),
                    "{larger:?} is admissible and strictly larger than the offer {kept:?}"
                );
            }
            if kept == all {
                seen.full += 1;
            } else {
                seen.strict_subset += 1;
            }
        }
        Err(OfferRefusal::NoAdmissibleSelection { .. }) => {
            for subset in subsets(n) {
                prop_assert!(
                    !admissible(case, &subset),
                    "refused as inadmissible, but {subset:?} is admissible"
                );
            }
            seen.none += 1;
        }
        Err(OfferRefusal::CutsDependency { offer, edges }) => {
            let kept = indices(&offer.remaining);
            prop_assert!(!edges.is_empty());
            prop_assert!(
                !closed(case, &kept),
                "a closed selection {kept:?} was refused"
            );
            prop_assert!(policy_admits(case, &kept));
            for larger in subsets(n).filter(|s| s.is_superset(&kept) && s.len() > kept.len()) {
                prop_assert!(
                    !policy_admits(case, &larger),
                    "{larger:?} is admissible by policy and larger than the refused {kept:?}"
                );
            }
            seen.cut += 1;
        }
    }
    Ok(())
}

/// NSP5 `test_offered_selection_is_the_largest_admissible`: the offered
/// selection satisfies every remaining repository's policy, is closed under
/// dependencies, and no strictly larger admissible selection exists; a
/// refusal means none is admissible, or the largest selection admissible by
/// policy cuts a dependency (and nothing larger is admissible by policy).
#[test]
fn test_offered_selection_is_the_largest_admissible() {
    let mut runner = TestRunner::new(runner_config(512));
    let seen = std::cell::RefCell::new(Seen::default());
    runner
        .run(&case(), |case| check(&case, &mut seen.borrow_mut()))
        .expect("the offered selection is the largest admissible");
    let seen = seen.into_inner();
    // The case counts, reported with the run's output.
    let _ = writeln!(
        std::io::stderr(),
        "cases: full {} strict subset {} none {} cut dependency {}",
        seen.full,
        seen.strict_subset,
        seen.none,
        seen.cut
    );
    // Vacuity guard: the generated cases cover a fully admissible closure,
    // a strict admissible subset, and no admissible selection at all.
    assert!(seen.full > 0, "no case had the full set admissible");
    assert!(seen.strict_subset > 0, "no case offered a strict subset");
    assert!(seen.none > 0, "no case had no admissible selection");
    assert!(seen.cut > 0, "no case cut a dependency");
}
