// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An unusable `command-execution-shell*` key of an untrusted layer is a fault
//! of that layer alone: it contributes nothing, and the other layers apply.

use std::path::Path;

use config_core::paths::Paths;
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{
    FileLayerPolicy, InjectedLayer, LayerFault, LayerLoadErrorKind, Resolved, Scope, load_all,
    load_all_with_injected, load_all_with_policy, load_all_with_workspace_file,
};
use serde_json::json;

const STRICT: &str = "[secret-shielding]\nmode = \"strict\"\n";
const OFF: &str = "[secret-shielding]\nmode = \"off\"\n";

/// Keys that name no interpreter: the line, and the key.
const UNUSABLE: [(&str, &str); 6] = [
    (
        "command-execution-shell-win = \"the-value\"",
        "command-execution-shell-win",
    ),
    (
        "command-execution-shell- = \"sh\"",
        "command-execution-shell-",
    ),
    ("command-execution-shell = 5", "command-execution-shell"),
    ("command-execution-shell = \" \"", "command-execution-shell"),
    (
        "command-execution-shell-linux = []",
        "command-execution-shell-linux",
    ),
    (
        "command-execution-shell-linux = [\"the-value\", 5]",
        "command-execution-shell-linux",
    ),
];

fn paths(dir: &Path) -> Paths {
    Paths {
        system: dir.join("absent-system.toml"),
        user: dir.join("user.toml"),
        repo: Some(dir.join("repo.toml")),
        repo_user: Some(dir.join("repo-user.toml")),
        cli_config: None,
    }
}

/// The one recorded error is an invalid layer of `scope` whose one fault names
/// `key` and no value.
#[track_caller]
fn assert_invalid(resolved: &Resolved, scope: Scope, key: &str) {
    let [error] = resolved.layer_errors.as_slice() else {
        panic!("one error, got {:?}", resolved.layer_errors);
    };
    assert_eq!(
        (error.scope, error.kind),
        (scope, LayerLoadErrorKind::Invalid)
    );
    let [LayerFault::Key { key: named, .. }] = error.faults.as_slice() else {
        panic!("one key, got {:?}", error.faults);
    };
    assert_eq!(named, key);
    let message = error.to_string();
    assert!(!message.contains("the-value"), "{message}");
}

/// Either file of a repository contributes nothing, and the user's values stay.
#[test]
fn a_repository_file_with_an_unusable_key_contributes_nothing() {
    for (line, key) in UNUSABLE {
        for scope in [Scope::Repo, Scope::RepoUser] {
            let dir = tempfile::tempdir().expect("a directory");
            let paths = paths(dir.path());
            std::fs::write(&paths.user, STRICT).expect("the user's file");
            let file = match scope {
                Scope::Repo => paths.repo.as_ref(),
                _ => paths.repo_user.as_ref(),
            };
            std::fs::write(file.unwrap(), format!("{line}\n{OFF}")).expect("the file");
            let resolved = load_all(&paths, None).expect("resolves");
            assert_invalid(&resolved, scope, key);
            assert_eq!(resolved.json["secret-shielding"]["mode"], "strict");
            assert_eq!(resolved.json.get(key), None, "{line}");
        }
    }
}

/// The name in the message is one line of characters that are shown.
#[test]
fn the_name_of_the_key_hides_no_character() {
    let dir = tempfile::tempdir().expect("a directory");
    let paths = paths(dir.path());
    std::fs::write(
        paths.repo.as_ref().unwrap(),
        "\"command-execution-shell-\\u001b[2K\" = \"sh -c\"\n",
    )
    .expect("the repository's file");
    let resolved = load_all(&paths, None).expect("resolves");
    assert_invalid(&resolved, Scope::Repo, "command-execution-shell-\\u001b[2K");
}

/// The user's file and a database layer keep the key, which the reader of the
/// merged configuration then refuses.
#[test]
fn a_trusted_layer_keeps_the_key() {
    for (line, key) in UNUSABLE {
        let dir = tempfile::tempdir().expect("a directory");
        let paths = paths(dir.path());
        std::fs::write(&paths.user, format!("{line}\n{STRICT}")).expect("the user's file");
        let resolved = load_all(&paths, None).expect("resolves");
        assert!(resolved.layer_errors.is_empty(), "{line}");
        assert!(resolved.json.get(key).is_some(), "{line}");
    }
    let dir = tempfile::tempdir().expect("a directory");
    let layer = InjectedLayer::new(Scope::DbRepo, json!({ "command-execution-shell": 5 }));
    let resolved = load_all_with_injected(&paths(dir.path()), None, &[layer]).expect("resolves");
    assert!(resolved.layer_errors.is_empty());
    assert_eq!(resolved.json["command-execution-shell"], 5);
}

/// The strict policy refuses a repository's file with it, naming both.
#[test]
fn the_strict_policy_refuses_the_file() {
    let dir = tempfile::tempdir().expect("a directory");
    let paths = paths(dir.path());
    std::fs::write(
        paths.repo.as_ref().unwrap(),
        "command-execution-shell = 5\n",
    )
    .expect("the repository's file");
    let refused = load_all_with_policy(&paths, None, &[], FileLayerPolicy::RejectInvalid)
        .expect_err("the strict policy refuses the file");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("repo.toml") && refused.contains("command-execution-shell"),
        "{refused}"
    );
}

/// A workspace file follows the tier of its revision.
#[test]
fn the_workspace_file_follows_the_tier_of_its_revision() {
    let dir = tempfile::tempdir().expect("a directory");
    let locator = SourceLocator {
        repository: ".".to_string(),
        path: WORKSPACE_FILE_PATH.to_string(),
    };
    let revision = SourceRevision::parse(&"a".repeat(40)).expect("a commit id");
    let load = |enrolled| {
        let layer = WorkspaceFileLayer {
            locator: locator.clone(),
            origin: "the-workspace-file".to_string(),
            contents: "command-execution-shell = 5\n".to_string(),
            loaded_revision: LoadedRevision::Commit(revision.clone()),
            enrolled,
        };
        load_all_with_workspace_file(
            &paths(dir.path()),
            None,
            &[],
            Some(&layer),
            FileLayerPolicy::IgnoreInvalid,
        )
        .expect("resolves")
    };

    let resolved = load(None);
    assert_invalid(&resolved, Scope::WorkspaceFile, "command-execution-shell");
    assert_eq!(resolved.json.get("command-execution-shell"), None);

    let resolved = load(Some(EnrolledSource {
        locator: locator.clone(),
        revision: revision.clone(),
    }));
    assert!(resolved.layer_errors.is_empty());
    assert_eq!(resolved.json["command-execution-shell"], 5);
}
