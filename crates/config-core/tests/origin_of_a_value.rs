// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A value's origin is the layer that set it: a layer that leaves the value as
//! it is does not take it over, and a pinned value stays its layer's.

use std::path::Path;

use config_core::paths::Paths;
use config_core::{InjectedLayer, Resolved, Scope, load_all_with_injected};
use serde_json::{Value, json};

const KEY: &str = "a-test-table.a-key";

/// Resolve `user` as the user's file with `layers` above it.
fn load(dir: &Path, user: &str, layers: &[InjectedLayer]) -> Resolved {
    let paths = Paths {
        system: dir.join("absent-system.toml"),
        user: dir.join("user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    std::fs::write(&paths.user, user).expect("the user's file");
    load_all_with_injected(&paths, None, layers).expect("resolves")
}

fn table(value: Value) -> Value {
    json!({ "a-test-table": value })
}

/// A `null` and an empty table leave the value, its scope and its fragment.
#[test]
fn a_layer_that_changes_nothing_takes_no_value_over() {
    let dir = tempfile::tempdir().expect("a directory");
    for nothing in [json!({ "a-key": null }), json!({}), json!(null)] {
        let resolved = load(
            dir.path(),
            "",
            &[
                InjectedLayer::with_fragment(
                    Scope::DbOrg,
                    table(json!({ "a-key": "the organization's" })),
                    "one",
                ),
                InjectedLayer::with_fragment(Scope::DbRepo, table(nothing.clone()), "two"),
            ],
        );
        let provenance = &resolved.provenance;
        assert_eq!(
            resolved.json["a-test-table"]["a-key"], "the organization's",
            "{nothing}"
        );
        assert_eq!(provenance.winner.get(KEY), Some(&Scope::DbOrg), "{nothing}");
        assert_eq!(
            provenance.fragment.get(KEY).map(String::as_str),
            Some("one"),
            "{nothing}"
        );
        assert_eq!(
            provenance.changes[KEY],
            [(Scope::DbOrg, json!("the organization's"))],
            "{nothing}"
        );
    }
}

/// A higher layer that sets the same value is its origin.
#[test]
fn a_layer_that_sets_the_same_value_is_its_origin() {
    let dir = tempfile::tempdir().expect("a directory");
    let resolved = load(
        dir.path(),
        "[a-test-table]\na-key = \"same\"\n",
        &[InjectedLayer::new(
            Scope::DbRepo,
            table(json!({ "a-key": "same" })),
        )],
    );
    assert_eq!(resolved.provenance.winner.get(KEY), Some(&Scope::DbRepo));
}

/// A pinned value stays, with its layer as its origin, when a higher layer gives
/// it or a table above it another value.
#[test]
fn a_pinned_value_stays_under_another_value_for_its_table() {
    let dir = tempfile::tempdir().expect("a directory");
    for (above, dropped) in [
        (json!([]), "a-test-table"),
        (json!("text"), "a-test-table"),
        (json!({ "a-key": "other" }), KEY),
    ] {
        let resolved = load(
            dir.path(),
            "enforced = [\"a-test-table.a-key\"]\n\n[a-test-table]\na-key = \"the user's\"\n",
            &[InjectedLayer::new(Scope::DbRepo, table(above.clone()))],
        );
        let provenance = &resolved.provenance;
        assert_eq!(
            resolved.json["a-test-table"]["a-key"], "the user's",
            "{above}"
        );
        assert_eq!(provenance.winner.get(KEY), Some(&Scope::User), "{above}");
        assert_eq!(provenance.winner.get("a-test-table"), None, "{above}");
        let value = above.get("a-key").unwrap_or(&above).clone();
        assert_eq!(
            provenance.dropped[dropped],
            [(Scope::DbRepo, value)],
            "{above}"
        );
    }
}
