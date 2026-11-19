// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA2: every unsafe plan is refused before anything is written.
//!
//! `specs/Workspace-Repositories.md` §"Project materializer protocol": "Reject
//! unknown projects, path traversal, absolute or overlapping roots, symlinked
//! destinations, unsupported capabilities, and dependencies outside the
//! grant." A property test over random valid plans, each either left alone
//! (the control) or broken in exactly one of those ways, judged by the shared
//! check (`validate::validate_plan`) and by the preparer's `authorize`, the only
//! way to obtain the `AuthorizedPlan` that `materialize` takes. The directory
//! the destination lives in is fingerprinted around each judgement: nothing
//! may be created, changed or removed.
//!
//! No mocks. The preparer's client points at this test executable only so it
//! can be constructed; `authorize` never invokes it. Symlinked destinations
//! are made with Unix symlinks, so the file is Unix-only.

#![cfg(unix)]

use ah_project_materializer::conformance::{compare_fingerprints, fingerprint};
use ah_project_materializer::protocol::*;
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::validate::{PlanAuthorization, RefusalClass, validate_plan};
use ah_project_materializer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerError,
    ProjectMaterializerPreparer, capability,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;

const SNAPSHOT: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// The refusal classes the campaign names, and the control.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Case {
    Control,
    Refuse(RefusalClass),
}

const CLASSES: [RefusalClass; 7] = [
    RefusalClass::UnknownProject,
    RefusalClass::PathTraversal,
    RefusalClass::AbsolutePath,
    RefusalClass::OverlappingRoots,
    RefusalClass::SymlinkedDestination,
    RefusalClass::UnsupportedCapability,
    RefusalClass::OutOfGrant,
];

/// The random material of one case.
#[derive(Clone, Debug)]
struct Input {
    repos: usize,
    nested: Vec<bool>,
    depends: Vec<u8>,
    commits: Vec<u64>,
    case: usize,
    pick: usize,
    variant: usize,
}

fn input() -> impl Strategy<Value = Input> {
    (1usize..=5)
        .prop_flat_map(|repos| {
            (
                Just(repos),
                proptest::collection::vec(any::<bool>(), repos),
                proptest::collection::vec(any::<u8>(), repos),
                proptest::collection::vec(any::<u64>(), repos),
                0..=CLASSES.len(),
                any::<usize>(),
                0usize..4,
            )
        })
        .prop_map(
            |(repos, nested, depends, commits, case, pick, variant)| Input {
                repos,
                nested,
                depends,
                commits,
                case,
                pick,
                variant,
            },
        )
}

/// A valid plan: one requested project holding every repository, each at a
/// distinct non-overlapping path, depending only on earlier ones.
fn valid_plan(input: &Input) -> Plan {
    let ids: Vec<String> = (0..input.repos).map(|i| format!("repo-{i}")).collect();
    let repositories = (0..input.repos)
        .map(|i| {
            let depends_on = (0..i)
                .filter(|j| input.depends[i] & (1 << (j % 8)) != 0)
                .map(|j| ids[j].clone())
                .collect();
            PlannedRepository {
                id: ids[i].clone(),
                path: if input.nested[i] {
                    format!("group-{i}/repo-{i}")
                } else {
                    format!("repo-{i}")
                },
                url: format!("https://git.example.invalid/{i}.git"),
                git_ref: Some("main".to_string()),
                commit: format!("{:040x}", u128::from(input.commits[i]) + 1),
                depends_on,
                reasons: vec![ClosureReason::Project {
                    project: "main".to_string(),
                }],
                credential: None,
                track: Vec::new(),
            }
        })
        .collect();
    Plan {
        snapshot_id: SNAPSHOT.to_string(),
        projects: vec!["main".to_string()],
        catalog: vec![
            CatalogProject {
                name: "main".to_string(),
                description: None,
                repositories: ids.clone(),
            },
            CatalogProject {
                name: "other".to_string(),
                description: None,
                repositories: Vec::new(),
            },
        ],
        repositories,
        build_inputs: Vec::new(),
        required_credentials: Vec::new(),
        required_capabilities: vec![capability::NETWORK_FETCH.to_string()],
        path_selection: None,
    }
}

/// Break `plan` (or its authorization, or the destination) in the way `class`
/// names.
fn break_plan(class: RefusalClass, input: &Input, plan: &mut Plan, auth: &mut PlanAuthorization) {
    let k = input.pick % plan.repositories.len();
    match class {
        RefusalClass::UnknownProject => match input.variant % 2 {
            0 => auth.projects.push("ghost".to_string()),
            _ => {
                plan.repositories[k].reasons = vec![ClosureReason::Project {
                    project: "ghost".to_string(),
                }]
            }
        },
        RefusalClass::PathTraversal => {
            plan.repositories[k].path =
                ["..", "../escape", "a/../../b", "a/.."][input.variant].to_string();
        }
        RefusalClass::AbsolutePath => {
            plan.repositories[k].path =
                ["/etc/repo", "C:/repo", "\\\\server\\share", "/"][input.variant].to_string();
        }
        RefusalClass::OverlappingRoots => {
            // A second root equal to, inside, or around an existing one.
            let existing = plan.repositories[k].path.clone();
            let path = match input.variant {
                0 => existing.clone(),
                1 => format!("{existing}/inner"),
                _ => existing.split('/').next().expect("non-empty").to_string(),
            };
            let mut extra = plan.repositories[k].clone();
            extra.id = "overlapping".to_string();
            extra.path = path;
            extra.depends_on.clear();
            // A single-component root is its own "around" root: nest instead.
            if extra.path == existing && input.variant >= 2 {
                plan.repositories[k].path = format!("{existing}/nested");
            }
            plan.catalog[0].repositories.push(extra.id.clone());
            plan.repositories.push(extra);
            if let Some(grant) = &mut auth.granted_repositories {
                grant.insert("overlapping".to_string());
            }
        }
        RefusalClass::SymlinkedDestination => {} // applied on disk by `prepare_destination`
        RefusalClass::UnsupportedCapability => {
            // Known but never granted, or outside the vocabulary.
            let name = [
                capability::BUILD_HOOKS,
                "teleport.repository",
                "x",
                "network",
            ][input.variant];
            plan.required_capabilities.push(name.to_string());
        }
        RefusalClass::OutOfGrant => {
            let grant = auth.granted_repositories.get_or_insert_with(BTreeSet::new);
            grant.extend(plan.repositories.iter().map(|repo| repo.id.clone()));
            grant.remove(&plan.repositories[k].id);
        }
        other => panic!("not a generated class: {other:?}"),
    }
}

/// Create what a symlinked-destination case needs on disk: the destination
/// itself a symlink to an empty directory, or a symlink inside it on the way
/// to a repository root.
fn prepare_destination(case: Case, input: &Input, plan: &Plan, root: &Path, destination: &Path) {
    if case != Case::Refuse(RefusalClass::SymlinkedDestination) {
        return;
    }
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere");
    #[cfg(unix)]
    if input.variant.is_multiple_of(2) {
        std::os::unix::fs::symlink(&elsewhere, destination).expect("symlink destination");
    } else {
        let repo = &plan.repositories[input.pick % plan.repositories.len()];
        let first = repo.path.split('/').next().expect("component");
        std::fs::create_dir_all(destination).expect("destination");
        std::os::unix::fs::symlink(&elsewhere, destination.join(first)).expect("symlink inside");
    }
}

/// Random plans with unknown projects, traversal, absolute paths, overlapping
/// roots, symlinked destinations, unsupported capabilities or out-of-grant
/// dependencies are refused — by the shared check and by `authorize` — before
/// any write; an unbroken plan is accepted.
/// @tag wa2
/// @tag materializer
/// @tag property
#[test]
fn test_materializer_plan_refuses_unsafe_layouts() {
    let program = std::env::current_exe().expect("current exe").display().to_string();
    let client = ProjectMaterializerClient::new(ProjectMaterializerDescriptor {
        id: "never-invoked".to_string(),
        argv: vec![program],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: capability::default_granted().into_iter().collect(),
        origin: DescriptorOrigin::Builtin,
    })
    .expect("client");
    let seen: Mutex<BTreeMap<Case, usize>> = Mutex::new(BTreeMap::new());

    let mut runner = TestRunner::new_with_rng(
        Config {
            cases: 400,
            failure_persistence: None,
            ..Config::default()
        },
        TestRng::deterministic_rng(RngAlgorithm::ChaCha),
    );
    let result = runner.run(&input(), |input| {
        let root = tempfile::tempdir().expect("tempdir");
        let preparer = ProjectMaterializerPreparer::new(
            client.clone(),
            PreparerDirs {
                cache_dir: root.path().join("cache"),
                state_dir: root.path().join("state"),
            },
            PreparerOptions::default(),
        );
        let destination = root.path().join("destination");
        let case = match CLASSES.get(input.case) {
            Some(class) => Case::Refuse(*class),
            None => Case::Control,
        };
        let mut plan = valid_plan(&input);
        let ids: BTreeSet<String> = plan.repositories.iter().map(|repo| repo.id.clone()).collect();
        let mut auth = PlanAuthorization {
            snapshot_id: SNAPSHOT.to_string(),
            projects: vec!["main".to_string()],
            repositories: None,
            granted_repositories: (input.variant.is_multiple_of(2)).then_some(ids),
            granted_capabilities: capability::default_granted(),
            destination: destination.clone(),
        };
        if let Case::Refuse(class) = case {
            break_plan(class, &input, &mut plan, &mut auth);
        }
        prepare_destination(case, &input, &plan, root.path(), &destination);

        let before = fingerprint(root.path(), &[]);
        let judged = validate_plan(&plan, &auth);
        let snapshot = ResolutionSnapshot {
            id: SNAPSHOT.to_string(),
            materializer: "never-invoked".to_string(),
            source: ResolvedSource {
                repository: "r".to_string(),
                revision: "main".to_string(),
                commit: "1".repeat(40),
            },
            data: serde_json::json!({}),
        };
        let authorized = preparer.authorize(
            &plan,
            &snapshot,
            &auth.projects,
            None,
            auth.granted_repositories.clone(),
            &destination,
        );
        let after = fingerprint(root.path(), &[]);
        prop_assert!(
            compare_fingerprints(&before, &after).is_ok(),
            "{:?} wrote: {:?}",
            case,
            compare_fingerprints(&before, &after)
        );

        match case {
            Case::Control => {
                prop_assert!(judged.is_ok(), "a valid plan was refused: {:?}", judged);
                prop_assert!(
                    authorized.is_ok(),
                    "a valid plan was not authorized: {:?}",
                    authorized.err()
                );
            }
            Case::Refuse(class) => {
                let refusals = judged.expect_err("a broken plan was accepted");
                prop_assert!(
                    refusals.iter().any(|refusal| refusal.class == class),
                    "{:?} not among {:?}",
                    class,
                    refusals
                );
                match authorized {
                    Err(ProjectMaterializerError::PlanRefused { .. })
                    | Err(ProjectMaterializerError::Destination(_)) => {}
                    other => {
                        prop_assert!(false, "authorize did not refuse {:?}: {:?}", class, other)
                    }
                }
            }
        }
        *seen.lock().expect("lock").entry(case).or_default() += 1;
        Ok(())
    });
    if let Err(failure) = result {
        panic!("{failure}");
    }

    // Vacuity guard: every refusal class, and the control, was generated.
    let seen = seen.into_inner().expect("lock");
    let log_dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log = log_dir.join("test_materializer_plan_refuses_unsafe_layouts.log");
    std::fs::write(&log, format!("cases per class: {seen:#?}\n")).expect("log");
    let total: usize = seen.values().sum();
    assert_eq!(
        total,
        400,
        "every generated case was judged (log: {})",
        log.display()
    );
    for class in CLASSES {
        assert!(
            seen.get(&Case::Refuse(class)).copied().unwrap_or(0) > 0,
            "the generator never produced {class:?}: {seen:?}"
        );
    }
    assert!(
        seen.get(&Case::Control).copied().unwrap_or(0) > 0,
        "no control case: {seen:?}"
    );
}
