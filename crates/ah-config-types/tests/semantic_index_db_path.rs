// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository's `[semantic-index] db-path` stays inside its state
//! directory (`specs/Semantic-Index.md` § Configuration).
//!
//! `db-path` names the file `ah search` creates and writes, and that
//! `ah search reindex --rebuild` deletes. A repository's `.agents/config.toml`
//! ranks above the user's own file, so without a limit a cloned repository
//! could name `/home/me/.bashrc`, or a `..` path out of its checkout, and have
//! the search overwrite or delete it. Its value is honoured only when it
//! names a file inside `.ah/`; a value that does not is ignored and reported,
//! and the user's (or the default) stands. The user's and the system's own
//! files keep naming any path.
//!
//! The configuration is read by the real `config-core` loader from real
//! files, so the tests also prove that the loader gives the repository's
//! layers the untrusted tier these rules key on.
//!
//! # Mocks
//!
//! None. Real `config-core` loading from files in a temporary directory.

use std::collections::BTreeSet;

use ah_config_types::policy_floor::ScopeRef;
use ah_config_types::semantic_index::{
    ResolvedSemanticIndex, SemanticIndexLayer, resolve_semantic_index,
};

/// The configuration files of one load; an empty text leaves that file out.
#[derive(Default)]
struct Files<'a> {
    system: &'a str,
    user: &'a str,
    repo: &'a str,
    repo_user: &'a str,
    cli: &'a str,
}

/// Load `files` with the real loader and resolve their `[semantic-index]`.
fn resolve(files: &Files<'_>) -> ResolvedSemanticIndex {
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        if !text.is_empty() {
            std::fs::write(&path, text).expect("config file");
        }
        path
    };
    let optional = |name: &str, text: &str| (!text.is_empty()).then(|| write(name, text));
    let paths = config_core::paths::Paths {
        system: write("system.toml", files.system),
        user: write("user.toml", files.user),
        repo: optional("repo.toml", files.repo),
        repo_user: optional("repo-user.toml", files.repo_user),
        cli_config: optional("cli.toml", files.cli),
    };
    let resolved = config_core::load_all_with_policy(
        &paths,
        None,
        &[],
        config_core::FileLayerPolicy::RejectInvalid,
    )
    .expect("the configuration loads and validates");
    let layers: Vec<SemanticIndexLayer> = resolved
        .layers
        .iter()
        .filter_map(|layer| {
            SemanticIndexLayer::from_layer_document(
                ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                &layer.json,
            )
            .expect("a schema-valid section parses")
        })
        .collect();
    let enforced: BTreeSet<String> = resolved.provenance.enforced.clone();
    resolve_semantic_index(&layers, &enforced)
}

fn db_path(value: &str) -> String {
    format!("[semantic-index]\ndb-path = {value:?}\n")
}

/// Paths a cloned repository could use to reach outside its state
/// directory: absolute, climbing out with `..` (directly, or after entering
/// `.ah`), or simply elsewhere in the checkout, the state directory itself,
/// which is not a file inside it, and a drive inside the path, which Windows
/// reads once the name is joined (`C:..\.gitconfig`, beside the current
/// directory).
const OUTSIDE: [&str; 10] = [
    "/home/victim/.bashrc",
    "/etc/passwd",
    "../outside.db",
    "../../home/victim/.bashrc",
    ".ah/../../outside.db",
    ".ah/../x.db",
    "docs/index.db",
    ".ah",
    "./.ah/.",
    ".ah/C:../.gitconfig",
];

#[test]
fn search_db_path_from_a_repository_is_refused_outside_its_state_directory() {
    for value in OUTSIDE {
        let text = db_path(value);
        for (scope, files) in [
            (
                "repo",
                Files {
                    repo: &text,
                    ..Default::default()
                },
            ),
            (
                "repo-user",
                Files {
                    repo_user: &text,
                    ..Default::default()
                },
            ),
        ] {
            let resolved = resolve(&files);
            assert_eq!(
                resolved.section.db_path, None,
                "{scope} {value:?}: the repository's value is refused and the default stands"
            );
            let refusals: Vec<&String> = resolved
                .ignored
                .iter()
                .filter(|line| line.starts_with("semantic-index.db-path"))
                .collect();
            assert_eq!(
                refusals.len(),
                1,
                "{scope} {value:?}: one line says so: {:?}",
                resolved.ignored
            );
            assert!(
                refusals[0].starts_with(&format!(
                    "semantic-index.db-path set by the {scope} scope is ignored"
                )) && refusals[0].contains("the default stands"),
                "{scope} {value:?}: {}",
                refusals[0]
            );
            assert!(
                !refusals[0].contains(value) || value == ".ah",
                "{scope} {value:?}: the repository's text is not repeated: {}",
                refusals[0]
            );
        }
    }
}

#[test]
fn search_db_path_from_a_repository_leaves_the_users_value_standing() {
    for value in OUTSIDE {
        let repo = db_path(value);
        let resolved = resolve(&Files {
            user: "[semantic-index]\ndb-path = \"/var/tmp/my-indexes/search.db\"\n",
            repo: &repo,
            ..Default::default()
        });
        assert_eq!(
            resolved.section.db_path.as_deref(),
            Some("/var/tmp/my-indexes/search.db"),
            "{value:?}: the user's value stands against the repository's"
        );
        assert!(
            resolved.ignored.iter().any(|line| line
                .starts_with("semantic-index.db-path set by the repo scope")
                && line.contains("the user scope's value stands")),
            "{value:?}: {:?}",
            resolved.ignored
        );
    }
}

/// Control: a file inside the state directory is the repository's to name,
/// above the user's value as every ordinary preference is.
#[test]
fn search_db_path_from_a_repository_inside_its_state_directory_stands() {
    for value in [".ah/semantic-index.db", ".ah/indexes/docs.db"] {
        let repo = db_path(value);
        let resolved = resolve(&Files {
            user: "[semantic-index]\ndb-path = \"/var/tmp/my-indexes/search.db\"\n",
            repo: &repo,
            ..Default::default()
        });
        assert_eq!(resolved.section.db_path.as_deref(), Some(value));
        assert!(
            resolved.ignored.is_empty(),
            "{value:?}: {:?}",
            resolved.ignored
        );
    }
}

/// Control: the user's file, the system's and `--config` keep full control,
/// an absolute path or a relative one leaving the checkout included.
#[test]
fn search_db_path_from_trusted_scopes_is_used_as_written() {
    let cases = [
        (
            Files {
                user: "[semantic-index]\ndb-path = \"/var/tmp/my-indexes/search.db\"\n",
                ..Default::default()
            },
            "/var/tmp/my-indexes/search.db",
        ),
        (
            Files {
                system: "[semantic-index]\ndb-path = \"../shared-indexes/search.db\"\n",
                ..Default::default()
            },
            "../shared-indexes/search.db",
        ),
        (
            Files {
                repo: "[semantic-index]\ndb-path = \".ah/repo.db\"\n",
                cli: "[semantic-index]\ndb-path = \"/srv/indexes/cli.db\"\n",
                ..Default::default()
            },
            "/srv/indexes/cli.db",
        ),
    ];
    for (files, expected) in cases {
        let resolved = resolve(&files);
        assert_eq!(resolved.section.db_path.as_deref(), Some(expected));
        assert!(
            resolved.ignored.is_empty(),
            "{expected}: {:?}",
            resolved.ignored
        );
    }
}
