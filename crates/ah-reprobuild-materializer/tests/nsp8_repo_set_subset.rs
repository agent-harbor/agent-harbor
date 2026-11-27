// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP8: a Reprobuild repo-set is a subset a starting point can name
//! (`specs/Named-Starting-Points.md` § "Subsets", NSP-AREQ5), and it resolves
//! and prepares as the equivalent Agent Harbor selection does.
//!
//! Real everything: a real Reprobuild workspace (the metadata repository,
//! member repositories with local bare remotes, built by `repro ws enable`),
//! this crate's adapter executable driven through the production preparer,
//! the shipped whole-workspace backend over a store on disk, the production
//! baseline publication (WA3's `SessionSubsetStore`; macOS has no
//! copy-on-write provider, so the baseline is a copy, the fallback path the
//! spec defines), and the recipe run in the prepared layout. No mocks.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use ah_cache_algebra::reference::Store;
use ah_named_starting_points::prepare::{TRACKED_REFERENCE, shipped_backend};
use ah_named_starting_points::{
    GitLsRemote, PreparationOutcome, PreparationRequest, PreparationState, PrepareError, Preparer,
    Publication, ResolveError, StartingPointDefinition, WhenBusy, parse_definition,
};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, ResolutionSnapshot, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::reprobuild::ReprobuildWorkspace;
use ah_session_subset::SessionSubsetStore;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use support::TestLog;

const WORKSPACE: &str = "ws_01JC0000000000000000000000";
const ENVIRONMENT: &str = "local";

fn adapter(ws: &ReprobuildWorkspace) -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: "reprobuild".to_string(),
        argv: vec![env!("CARGO_BIN_EXE_ah-reprobuild-materializer").to_string()],
        protocol_version: PROTOCOL_VERSION,
        config: Some(json!({ "repro": ws.repro })),
        required_capabilities: vec![capability::NETWORK_FETCH.to_string()],
        origin: DescriptorOrigin::Builtin,
    }
}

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

fn materializer(ws: &ReprobuildWorkspace, dirs: PreparerDirs) -> ProjectMaterializerPreparer {
    ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(adapter(ws)).expect("client"),
        dirs,
        PreparerOptions {
            isolation: isolation(),
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    )
}

/// A preparer of the shipped whole-workspace backend over its own state
/// directory, materializing through the Reprobuild adapter.
fn preparer(ws: &ReprobuildWorkspace, base: &Path, dirs: PreparerDirs) -> Preparer {
    let state = PreparationState::open(base.join("state")).expect("state");
    let backend =
        shipped_backend(&state, ah_cache_algebra::CacheMode::WholeWorkspace).expect("backend");
    let views = SessionSubsetStore::new(state.subsets_dir(), None).expect("views");
    Preparer::new(
        state,
        materializer(ws, dirs),
        Box::new(backend),
        views,
        "org-nsp8",
    )
}

fn definition(name: &str, source: Value) -> StartingPointDefinition {
    definition_with_cache(name, source, json!({ "mode": "whole-workspace" }))
}

fn definition_with_cache(name: &str, source: Value, cache: Value) -> StartingPointDefinition {
    let table = json!({
        "source": source,
        "materializer": "reprobuild",
        // The recipe lists the prepared layout, so the artifact's content
        // says which repositories it was built from.
        "recipe": { "commands": [["sh", "-c", "ls > build-listing.txt"]] },
        "cache": cache,
    });
    parse_definition(name, &table, &BTreeSet::from(["reprobuild".to_string()]))
        .unwrap_or_else(|refusals| panic!("definition {name}: {refusals:?}"))
}

async fn prepare(
    preparer: &Preparer,
    definition: &StartingPointDefinition,
    snapshot: &ResolutionSnapshot,
) -> Result<Publication, PrepareError> {
    let heads = GitLsRemote::default();
    let request = PreparationRequest {
        definition,
        trusted: true,
        origin_scope: "db-workspace",
        environment: ENVIRONMENT,
        reference: TRACKED_REFERENCE,
        heads: &heads,
    };
    match preparer.prepare(&request, snapshot, WhenBusy::Wait).await? {
        PreparationOutcome::Prepared(publication) => Ok(publication),
        other => panic!("expected a new publication: {other:?}"),
    }
}

/// A Reprobuild repo-set resolves to the same repository set as the
/// equivalent Agent Harbor selection and prepares the same starting point
/// (the same descriptor, closure, cache artifact and backend); a repo-set
/// that does not exist is refused with the names that do.
/// @tag nsp8
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_nsp8_repo_set_is_a_subset() {
    let mut log = TestLog::new("e2e_nsp8_repo_set_is_a_subset");
    let ws = ReprobuildWorkspace::build_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    ws.apply_process_environment();
    let base = ws.base.join("prepared-nsp8");
    std::fs::create_dir_all(&base).expect("base");
    let dirs = PreparerDirs {
        cache_dir: base.join("cache"),
        state_dir: base.join("materializer-state"),
    };
    let preparer = preparer(&ws, &base, dirs.clone());
    let snapshot = materializer(&ws, dirs)
        .resolve(&source(&ws))
        .await
        .expect("resolve the workspace");

    // The repo-set `shared` (members `lib` and `util`) against the explicit
    // selection of the same repositories. The names differ; nothing else.
    let by_repo_set = definition(
        "via-repo-set",
        json!({ "workspace": WORKSPACE, "subset": "shared" }),
    );
    let explicit = definition(
        "via-selection",
        json!({ "workspace": WORKSPACE, "repositories": ["lib", "util"] }),
    );
    let from_set = prepare(&preparer, &by_repo_set, &snapshot).await.expect("repo-set");
    let from_selection = prepare(&preparer, &explicit, &snapshot).await.expect("selection");
    log.line(format!(
        "repo-set: {from_set:#?}\nselection: {from_selection:#?}"
    ));

    // Vacuity guard: a real, non-empty closure that is the repo-set's
    // members and nothing else, and an artifact built from exactly those.
    assert_eq!(
        from_set.closure,
        vec!["lib".to_string(), "util".to_string()],
        "the repo-set's members ({})",
        log.path().display()
    );
    let store =
        Store::open(preparer.state().backend_store(ah_cache_algebra::CacheMode::WholeWorkspace))
            .expect("the backend's store");
    let entry =
        store.entry_outputs(&store.artifact(&from_set.artifact).expect("artifact").entries[0]);
    let listing = std::fs::read_to_string(entry.join("build-listing.txt")).expect("the recipe ran");
    let listed: Vec<&str> = listing.lines().collect();
    assert!(
        listed.contains(&"lib")
            && listed.contains(&"util")
            && !listed.contains(&"app")
            && !listed.contains(&"tool"),
        "the artifact was built from the repo-set's repositories only: {listed:?}"
    );

    // The same repository set, the same starting point.
    assert_eq!(from_set.closure, from_selection.closure);
    assert_eq!(
        from_set.descriptor, from_selection.descriptor,
        "the same descriptor"
    );
    assert_eq!(from_set.cache_key, from_selection.cache_key);
    assert_eq!(
        from_set.artifact, from_selection.artifact,
        "the same cache artifact"
    );
    assert_eq!(from_set.backend, from_selection.backend);
    assert_ne!(
        from_set.key, from_selection.key,
        "two definitions, two keys: only the name differs"
    );

    // Negative control: a repo-set that does not exist, with the names that do.
    let missing = definition(
        "via-nothing",
        json!({ "workspace": WORKSPACE, "subset": "nothing" }),
    );
    match prepare(&preparer, &missing, &snapshot).await {
        Err(PrepareError::Resolve(ResolveError::UnknownSubset { name, available })) => {
            assert_eq!(name, "nothing");
            for expected in ["cli", "shared", "web"] {
                assert!(available.contains(&expected.to_string()), "{available:?}");
            }
            let message = ResolveError::UnknownSubset { name, available }.to_string();
            assert!(message.contains("shared"), "{message}");
        }
        other => panic!(
            "a repo-set that does not exist must be refused with the available names: {other:?}"
        ),
    }
}

/// A preparer runs one backend; a definition that declares another is
/// refused before anything is built, naming both (the declaration is what
/// selects the backend, so a preparer that ignored it would build the
/// starting point with caches its definition did not ask for).
/// @tag nsp8
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_nsp8_preparer_refuses_a_backend_it_does_not_run() {
    let mut log = TestLog::new("e2e_nsp8_preparer_refuses_a_backend_it_does_not_run");
    let ws = ReprobuildWorkspace::build_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    ws.apply_process_environment();
    let base = ws.base.join("prepared-nsp8-backend");
    std::fs::create_dir_all(&base).expect("base");
    let dirs = PreparerDirs {
        cache_dir: base.join("cache"),
        state_dir: base.join("materializer-state"),
    };
    let preparer = preparer(&ws, &base, dirs.clone());
    let snapshot = materializer(&ws, dirs).resolve(&source(&ws)).await.expect("resolve");
    let source = json!({ "workspace": WORKSPACE, "repositories": ["lib"] });

    // The preparer runs the shipped whole-workspace backend: a definition
    // declaring another backend is refused, and nothing was built for it.
    let declared = definition_with_cache(
        "declares-reprobuild",
        source.clone(),
        json!({ "mode": "whole-workspace", "backend": "reprobuild" }),
    );
    match prepare(&preparer, &declared, &snapshot).await {
        Err(PrepareError::Invalid(message)) => {
            log.line(message.clone());
            assert!(
                message.contains("declares the cache backend reprobuild"),
                "{message}"
            );
            assert!(message.contains("ah-whole-workspace"), "{message}");
        }
        other => panic!("a backend the preparer does not run must be refused: {other:?}"),
    }
    assert!(
        std::fs::read_dir(
            preparer
                .state()
                .backend_store(ah_cache_algebra::CacheMode::WholeWorkspace)
                .join("entries")
        )
        .expect("entries")
        .next()
        .is_none(),
        "nothing was built for the refused definition"
    );

    // Negative control: the same selection declaring no backend, or the
    // shipped backend's own name, is prepared.
    for (name, cache) in [
        ("declares-nothing", json!({ "mode": "whole-workspace" })),
        (
            "declares-the-shipped-backend",
            json!({ "mode": "whole-workspace", "backend": "ah-whole-workspace" }),
        ),
    ] {
        let definition = definition_with_cache(name, source.clone(), cache);
        let published = prepare(&preparer, &definition, &snapshot).await.expect(name);
        assert_eq!(published.backend.name, "ah-whole-workspace");
    }
}
