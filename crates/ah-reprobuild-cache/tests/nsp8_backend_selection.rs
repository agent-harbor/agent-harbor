// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP8: the cache backend is selected by a definition's declaration
//! (`cache.backend`), and no Agent Harbor path assumes Reprobuild
//! (`specs/Named-Starting-Points.md` § "Selecting a backend").
//!
//! Real definitions parsed by the production parser, the production
//! `select_backend` over a real preparation state on disk, and the Reprobuild
//! factory registered the way a composing program registers it. `describe`
//! is answered by the backends themselves; no `repro` runs (opening a
//! backend starts nothing). No mocks.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::protocol::CacheMode;
use ah_cache_algebra::registry::BackendRegistry;
use ah_named_starting_points::definition::RefusalReason;
use ah_named_starting_points::prepare::select_backend;
use ah_named_starting_points::{
    PreparationState, PrepareError, StartingPointDefinition, parse_definition,
};
use ah_reprobuild_cache::{BackendConfig, register};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const WORKSPACE: &str = "ws_01JC0000000000000000000000";

fn table(cache: Value) -> Value {
    json!({
        "source": { "workspace": WORKSPACE, "repositories": ["app"] },
        "cache": cache,
    })
}

fn definition(cache: Value) -> StartingPointDefinition {
    parse_definition(
        "web",
        &table(cache),
        &BTreeSet::from(["plain-git".to_string()]),
    )
    .unwrap_or_else(|refusals| panic!("definition: {refusals:?}"))
}

fn describe(backend: &dyn CacheBackend) -> (String, CacheMode) {
    let described = backend.describe().expect("describe");
    (described.name, described.mode)
}

/// A definition's `cache.backend` selects the registered backend; a
/// definition that declares none runs on the shipped backend of its mode,
/// whether or not Reprobuild is registered; an id nobody registered is
/// refused with the registered ids; a malformed id is refused by the parser.
/// @tag nsp8
#[test]
fn e2e_nsp8_backend_is_selected_by_declaration() {
    let state_dir = tempfile::tempdir().expect("state");
    let state = PreparationState::open(state_dir.path().join("state")).expect("state");
    let declared = definition(json!({ "mode": "composable", "backend": "reprobuild" }));
    let undeclared = definition(json!({ "mode": "composable" }));
    assert_eq!(declared.cache_backend.as_deref(), Some("reprobuild"));
    assert_eq!(undeclared.cache_backend, None);

    // A program that registers no backend of another project: the shipped
    // backend serves the undeclared definition, and the declared one is
    // refused, naming what is registered (nothing). No path assumes
    // Reprobuild.
    let bare = BackendRegistry::new();
    let shipped = select_backend(&bare, &undeclared, &state).expect("the shipped backend");
    assert_eq!(
        describe(shipped.as_ref()),
        ("ah-composable-reference".to_string(), CacheMode::Composable)
    );
    match select_backend(&bare, &declared, &state) {
        Err(PrepareError::Invalid(message)) => {
            assert!(
                message.contains("\"reprobuild\" is not registered"),
                "{message}"
            );
            assert!(message.contains("registered: none"), "{message}");
        }
        Err(other) => panic!("the wrong refusal: {other}"),
        Ok(backend) => panic!(
            "an unregistered backend was selected: {:?}",
            describe(backend.as_ref())
        ),
    }

    // The composing program registers the Reprobuild backend: the declared
    // definition selects it, over a store of its own; the undeclared one is
    // unchanged.
    let mut registry = BackendRegistry::new();
    register(&mut registry, BackendConfig::default()).expect("register");
    assert_eq!(registry.ids(), vec!["reprobuild".to_string()]);
    let selected = select_backend(&registry, &declared, &state).expect("the Reprobuild backend");
    assert_eq!(
        describe(selected.as_ref()),
        ("reprobuild".to_string(), CacheMode::Composable)
    );
    assert!(
        state
            .registered_backend_store("reprobuild", CacheMode::Composable)
            .join("entries")
            .is_dir(),
        "the backend keeps its store under the preparation state"
    );
    let whole = definition(json!({ "backend": "reprobuild" }));
    let selected = select_backend(&registry, &whole, &state).expect("whole-workspace");
    assert_eq!(
        describe(selected.as_ref()),
        ("reprobuild".to_string(), CacheMode::WholeWorkspace)
    );
    let still_shipped = select_backend(&registry, &undeclared, &state).expect("shipped");
    assert_eq!(
        describe(still_shipped.as_ref()),
        ("ah-composable-reference".to_string(), CacheMode::Composable),
        "registering a backend changes nothing for a definition that declares none"
    );

    // Negative control: another id, with the registered ones named.
    let other = definition(json!({ "backend": "bazel" }));
    match select_backend(&registry, &other, &state) {
        Err(PrepareError::Invalid(message)) => {
            assert!(message.contains("\"bazel\" is not registered"), "{message}");
            assert!(message.contains("registered: reprobuild"), "{message}");
        }
        Err(other) => panic!("the wrong refusal: {other}"),
        Ok(_) => panic!("an unregistered backend was selected"),
    }

    // A malformed id is refused where the definition is parsed, naming the
    // field; the same definition with a well-formed id parses (above).
    let refused = parse_definition(
        "web",
        &table(json!({ "backend": "Reprobuild/../x" })),
        &BTreeSet::from(["plain-git".to_string()]),
    )
    .expect_err("a malformed backend id");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].field, "cache.backend");
    assert_eq!(refused[0].reason, RefusalReason::InvalidCacheBackend);
}
