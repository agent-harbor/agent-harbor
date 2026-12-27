// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A protected (security-critical) key and every table that holds one have a
//! value of their kind, in a configuration file as in a database layer.
//!
//! An untrusted layer that gives another value there contributes nothing; of any
//! other layer only that value is ignored. Each time the layer and the key are
//! named. The keys are taken from the key list, so a key added to it is covered.

use std::collections::BTreeSet;
use std::path::Path;

use ah_config_types::policy_floor::SecurityCriticalKey;
use config_core::paths::Paths;
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{
    FileLayerPolicy, InjectedLayer, LayerFault, LayerLoadErrorKind, Resolved, Scope, load_all,
    load_all_with_injected, load_all_with_policy, load_all_with_workspace_file,
};
use serde_json::{Value, json};

/// A key that is not protected, and that every layer may set.
const OTHER: &str = "a-test-key";

/// The name a `*` of the key list gets here.
const ENTRY: &str = "an.entry";

/// Every table above a protected key, as a list of names.
fn tables() -> BTreeSet<Vec<String>> {
    let mut tables = BTreeSet::new();
    for key in SecurityCriticalKey::ALL {
        let names: Vec<String> = key
            .dotted()
            .split('.')
            .map(|name| if name == "*" { ENTRY } else { name }.to_string())
            .collect();
        for depth in 1..names.len() {
            tables.insert(names[..depth].to_vec());
        }
    }
    assert!(tables.contains(&vec!["branch".to_string()]));
    assert!(tables.contains(&vec!["extensions".to_string(), "trust".to_string()]));
    tables
}

/// Every protected key, as a list of names, with a value of its kind and those
/// of another kind. `[agent-config]` judges its own values and is left out.
fn keys() -> Vec<(Vec<String>, Value, Vec<Value>)> {
    let mut keys = Vec::new();
    for key in SecurityCriticalKey::ALL {
        if key.dotted().starts_with("agent-config.") {
            continue;
        }
        let names = key
            .dotted()
            .split('.')
            .map(|name| if name == "*" { ENTRY } else { name }.to_string())
            .collect();
        let (own, others) = match key {
            // A list of tables.
            SecurityCriticalKey::SecretShieldingSources => (
                json!([{ "from-files": ["a"] }, {}]),
                vec![
                    json!([["a"]]),
                    json!([{ "from-files": ["a"] }, ["b"]]),
                    json!(["text"]),
                    json!({ "from-files": ["a"] }),
                    json!("text"),
                ],
            ),
            // A table.
            SecurityCriticalKey::TelemetryOtelHeadersEnv
            | SecurityCriticalKey::VcsActivityMetricsAuthors => (
                json!({ "a": "text" }),
                vec![json!([]), json!(["text"]), json!("text")],
            ),
            // A single value or a list of them.
            _ => (
                json!(["text", 1]),
                vec![
                    json!({ "a": null }),
                    json!({}),
                    json!([["a"]]),
                    json!(["text", { "a": null }]),
                ],
            ),
        };
        keys.push((names, own, others));
    }
    keys
}

/// A document with `value` at `path`, and [`OTHER`] set.
fn document(path: &[String], value: Value) -> Value {
    let mut document = path.iter().rev().fold(value, |inner, name| json!({ name.as_str(): inner }));
    document[OTHER] = json!("set");
    document
}

fn at<'a>(document: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(document, |node, name| node.get(name))
}

fn paths(dir: &Path) -> Paths {
    Paths {
        system: dir.join("absent-system.toml"),
        user: dir.join("user.toml"),
        repo: Some(dir.join("repo.toml")),
        repo_user: None,
        cli_config: None,
    }
}

/// The one recorded error: its scope, its kind and the keys it names.
#[track_caller]
fn the_error(resolved: &Resolved) -> (Scope, LayerLoadErrorKind, Vec<String>) {
    let [error] = resolved.layer_errors.as_slice() else {
        panic!("one error, got {:?}", resolved.layer_errors);
    };
    let keys = error
        .faults
        .iter()
        .map(|fault| match fault {
            LayerFault::Key { key, .. } => key.clone(),
            LayerFault::Syntax { .. } => panic!("{fault}"),
        })
        .collect();
    (error.scope, error.kind, keys)
}

/// A repository's file with any of these tables as an array contributes
/// nothing, and the user's values stay.
#[test]
fn a_repository_file_with_another_value_for_a_table_contributes_nothing() {
    let dir = tempfile::tempdir().expect("a directory");
    let paths = paths(dir.path());
    std::fs::write(
        &paths.user,
        "a-test-key = \"the user's\"\n\n[extensions.trust]\nunsigned = \"refuse\"\n",
    )
    .expect("the user's file");
    let sections: BTreeSet<String> = tables().into_iter().map(|path| path[0].clone()).collect();
    for section in sections {
        std::fs::write(
            paths.repo.as_ref().unwrap(),
            format!("a-test-key = \"the repository's\"\n{section} = []\n"),
        )
        .expect("the repository's file");
        let resolved = load_all(&paths, None).expect("resolves");
        let (scope, kind, keys) = the_error(&resolved);
        assert_eq!(
            (scope, kind),
            (Scope::Repo, LayerLoadErrorKind::Invalid),
            "{section}"
        );
        assert!(keys.contains(&section), "{section}: {keys:?}");
        assert_eq!(resolved.json[OTHER], "the user's", "{section}");
        assert_eq!(
            resolved.json["extensions"]["trust"]["unsigned"], "refuse",
            "{section}"
        );
        assert_eq!(resolved.provenance.winner.get(&section), None, "{section}");
    }
}

/// A database layer with any of these tables, at any depth, as another value
/// keeps the rest of its document, and the user's value of that table stays.
#[test]
fn a_database_layer_loses_only_the_table_of_another_kind() {
    let dir = tempfile::tempdir().expect("a directory");
    // The user's own table stays, whole.
    let users = paths(dir.path());
    std::fs::write(&users.user, "[secret-shielding]\nmode = \"strict\"\n")
        .expect("the user's file");
    let layer = InjectedLayer::new(Scope::DbRepo, json!({ "secret-shielding": ["off"] }));
    let resolved = load_all_with_injected(&users, None, &[layer]).expect("resolves");
    assert_eq!(resolved.json["secret-shielding"]["mode"], "strict");
    assert_eq!(the_error(&resolved).2, ["secret-shielding"]);
    std::fs::remove_file(&users.user).expect("remove the user's file");

    for path in tables() {
        for value in [json!([]), json!([["a"]]), json!("text"), json!(true)] {
            let layer = InjectedLayer::with_fragment(
                Scope::DbRepo,
                document(&path, value.clone()),
                "a-fragment",
            );
            let resolved =
                load_all_with_injected(&paths(dir.path()), None, &[layer]).expect("resolves");
            assert_eq!(
                the_error(&resolved),
                (
                    Scope::DbRepo,
                    LayerLoadErrorKind::ValueIgnored,
                    vec![path.join(".")]
                ),
                "{path:?} {value}"
            );
            let message = resolved.layer_errors[0].to_string();
            assert!(message.contains("fragment a-fragment"), "{message}");
            assert_eq!(at(&resolved.json, &path), None, "{path:?} {value}");
            assert_eq!(resolved.json[OTHER], "set", "{path:?} {value}");
        }
    }
}

/// A database layer that gives a protected key a value of another kind keeps the
/// rest of its document, and the user's value of the key stays.
#[test]
fn a_database_layer_loses_only_the_key_of_another_kind() {
    let dir = tempfile::tempdir().expect("a directory");
    let users = paths(dir.path());
    for (table, key, users_value) in [
        ("secret-shielding", "mode", "strict"),
        ("extensions.trust", "unsigned", "refuse"),
        ("credentials", "storage", "encrypted-file"),
    ] {
        std::fs::write(
            &users.user,
            format!("[{table}]\n{key} = \"{users_value}\"\n"),
        )
        .expect("the user's file");
        let path: Vec<String> = table.split('.').chain([key]).map(str::to_string).collect();
        let layer = InjectedLayer::new(Scope::DbRepo, document(&path, json!({ "a": null })));
        let resolved = load_all_with_injected(&users, None, &[layer]).expect("resolves");
        assert_eq!(at(&resolved.json, &path), Some(&json!(users_value)));
        assert_eq!(the_error(&resolved).2, [path.join(".")]);
    }
    std::fs::remove_file(&users.user).expect("remove the user's file");

    for (path, own, others) in keys() {
        let load = |value: &Value| {
            let layer = InjectedLayer::new(Scope::DbRepo, document(&path, value.clone()));
            load_all_with_injected(&paths(dir.path()), None, &[layer]).expect("resolves")
        };
        for value in others {
            let resolved = load(&value);
            assert_eq!(
                the_error(&resolved),
                (
                    Scope::DbRepo,
                    LayerLoadErrorKind::ValueIgnored,
                    vec![path.join(".")]
                ),
                "{path:?} {value}"
            );
            assert_eq!(at(&resolved.json, &path), None, "{path:?} {value}");
            assert_eq!(resolved.json[OTHER], "set", "{path:?} {value}");
        }
        for value in [own, json!(null)] {
            let errors = load(&value).layer_errors;
            assert!(errors.is_empty(), "{path:?} {value}: {errors:?}");
        }
    }
}

/// A repository's file with a protected key of another kind contributes nothing.
#[test]
fn a_repository_file_with_a_key_of_another_kind_contributes_nothing() {
    let dir = tempfile::tempdir().expect("a directory");
    let paths = paths(dir.path());
    for hook in ["{ a = \"b\" }", "[[\"a\"]]"] {
        std::fs::write(
            paths.repo.as_ref().unwrap(),
            format!("a-test-key = \"the repository's\"\n\n[branch]\npre-create = {hook}\n"),
        )
        .expect("the repository's file");
        let resolved = load_all(&paths, None).expect("resolves");
        assert_eq!(
            the_error(&resolved),
            (
                Scope::Repo,
                LayerLoadErrorKind::Invalid,
                vec!["branch.pre-create".to_string()]
            ),
            "{hook}"
        );
        assert_eq!(resolved.json.get(OTHER), None, "{hook}");
    }
}

/// A table and an absent or `null` one are no fault.
#[test]
fn a_table_and_a_null_are_no_fault() {
    let dir = tempfile::tempdir().expect("a directory");
    for path in tables() {
        for value in [json!({}), json!(null)] {
            let layer = InjectedLayer::new(Scope::DbRepo, document(&path, value.clone()));
            let resolved =
                load_all_with_injected(&paths(dir.path()), None, &[layer]).expect("resolves");
            let errors = &resolved.layer_errors;
            assert!(errors.is_empty(), "{path:?} {value}: {errors:?}");
        }
    }
}

/// The user's file keeps its other tables when one of them is no table.
#[test]
fn the_users_file_keeps_its_other_tables() {
    let dir = tempfile::tempdir().expect("a directory");
    let paths = paths(dir.path());
    std::fs::write(
        &paths.user,
        "network = []\n\n[secret-shielding]\nmode = \"strict\"\n",
    )
    .expect("the user's file");
    let resolved = load_all(&paths, None).expect("resolves");
    assert_eq!(
        the_error(&resolved),
        (
            Scope::User,
            LayerLoadErrorKind::ValueIgnored,
            vec!["network".to_string()]
        )
    );
    assert_eq!(resolved.json["secret-shielding"]["mode"], "strict");
    assert_eq!(resolved.json.get("network"), None);

    // Under the strict policy the file is refused, naming it and the table.
    let refused = load_all_with_policy(&paths, None, &[], FileLayerPolicy::RejectInvalid)
        .expect_err("the strict policy refuses the file");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("user.toml") && refused.contains("network"),
        "{refused}"
    );
}

/// A file named with `--config` is refused.
#[test]
fn a_named_file_with_another_value_for_a_table_is_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    let named = dir.path().join("named.toml");
    std::fs::write(&named, "branch = []\n").expect("the named file");
    let paths = Paths {
        cli_config: Some(named),
        ..paths(dir.path())
    };
    let refused = load_all(&paths, None).expect_err("a named file is refused");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("named.toml") && refused.contains("branch"),
        "{refused}"
    );
}

/// The workspace file's tier is its revision's: a revision that is not the
/// enrolled one contributes nothing, and the enrolled one loses the table.
#[test]
fn the_workspace_file_follows_the_tier_of_its_revision() {
    let dir = tempfile::tempdir().expect("a directory");
    let locator = SourceLocator {
        repository: ".".to_string(),
        path: WORKSPACE_FILE_PATH.to_string(),
    };
    let revision = SourceRevision::parse(&"a".repeat(40)).expect("a commit id");
    let file = |enrolled| WorkspaceFileLayer {
        locator: locator.clone(),
        origin: "the-workspace-file".to_string(),
        contents: "a-test-key = \"set\"\nbranch = [\"a\", \"b\"]\n".to_string(),
        loaded_revision: LoadedRevision::Commit(revision.clone()),
        enrolled,
    };
    let load = |layer: &WorkspaceFileLayer| {
        load_all_with_workspace_file(
            &paths(dir.path()),
            None,
            &[],
            Some(layer),
            FileLayerPolicy::IgnoreInvalid,
        )
        .expect("resolves")
    };

    let resolved = load(&file(None));
    assert_eq!(the_error(&resolved).1, LayerLoadErrorKind::Invalid);
    assert_eq!(resolved.json.get(OTHER), None);
    assert_eq!(resolved.json.get("branch"), None);

    let resolved = load(&file(Some(EnrolledSource {
        locator: locator.clone(),
        revision: revision.clone(),
    })));
    assert_eq!(the_error(&resolved).1, LayerLoadErrorKind::ValueIgnored);
    assert_eq!(resolved.json[OTHER], "set");
    assert_eq!(resolved.json.get("branch"), None);
}

/// A database document that is no table at all contributes nothing.
#[test]
fn a_database_document_that_is_no_table_contributes_nothing() {
    let dir = tempfile::tempdir().expect("a directory");
    let paths = paths(dir.path());
    std::fs::write(&paths.user, "a-test-key = \"the user's\"\n").expect("the user's file");
    let layer = InjectedLayer::new(Scope::DbRepo, json!([]));
    let resolved = load_all_with_injected(&paths, None, &[layer]).expect("resolves");
    assert_eq!(the_error(&resolved).1, LayerLoadErrorKind::Invalid);
    assert_eq!(resolved.json[OTHER], "the user's");
}
