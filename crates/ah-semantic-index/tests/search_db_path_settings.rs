// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search` settings keep a repository's index inside the repository's
//! state directory (`specs/Semantic-Index.md` § Configuration).
//!
//! `ah search` opens the index at the settings' `db_path` under the
//! repository root, writes it, and with `reindex --rebuild` deletes it. A
//! cloned repository's `.agents/config.toml` naming an absolute path, or a
//! `..` path out of its checkout, must not move that file: its value is
//! ignored, reported, and the default (or the user's value) stands. The
//! user's own file keeps naming any path.
//!
//! # Mocks
//!
//! None: the layers are TOML text with the tiers the real loader gives them
//! (`ah-config-types/tests/semantic_index_db_path.rs` loads them with it).

mod common;

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
use ah_semantic_index::settings::{DEFAULT_DB_PATH, ProcessSecrets, SearchSettings};
use common::Log;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const USER: ConfigScopeTier = ConfigScopeTier::Configured;
const REPO: ConfigScopeTier = ConfigScopeTier::Untrusted;

/// The settings of `layers` (scope tag, tier, TOML text), lowest first.
fn settings(layers: &[(&str, ConfigScopeTier, String)]) -> SearchSettings {
    let layers: Vec<SemanticIndexLayer> = layers
        .iter()
        .map(|(tag, tier, text)| {
            let document =
                serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap()).unwrap();
            SemanticIndexLayer::from_layer_document(ScopeRef::new(*tag, *tier), &document)
                .unwrap()
                .unwrap()
        })
        .collect();
    SearchSettings::from_config(
        &resolve_semantic_index(&layers, &BTreeSet::new()),
        &ProcessSecrets,
    )
    .unwrap()
}

fn db_path(value: &str) -> String {
    format!("[semantic-index]\ndb-path = {value:?}\nembedding-provider = \"none\"\n")
}

/// What a repository could name to reach a file outside its state
/// directory.
fn outside_values(victim: &Path) -> Vec<String> {
    vec![
        victim.display().to_string(),
        "/etc/passwd".to_string(),
        "../outside.db".to_string(),
        "../../victim/.bashrc".to_string(),
        ".ah/../../outside.db".to_string(),
        ".ah/../README.md".to_string(),
        "docs/index.db".to_string(),
    ]
}

#[test]
fn search_db_path_a_repository_cannot_move_the_index_out_of_its_state_directory() {
    let log =
        Log::new("search_db_path_a_repository_cannot_move_the_index_out_of_its_state_directory");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let victim = dir.path().join("victim/.bashrc");
    for value in outside_values(&victim) {
        let settings = settings(&[("repo", REPO, db_path(&value))]);
        log.write(&format!(
            "{value:?} -> {:?}; {:?}",
            settings.db_path, settings.ignored
        ));
        assert_eq!(
            settings.db_path,
            PathBuf::from(DEFAULT_DB_PATH),
            "{value:?}: the default stands"
        );
        // Where `ah search` opens, writes and deletes it.
        let opened = root.join(&settings.db_path);
        assert!(
            opened.starts_with(root.join(".ah")),
            "{value:?}: the index stays in the state directory, not at {}",
            opened.display()
        );
        assert!(
            settings.ignored.iter().any(|line| {
                line.starts_with("semantic-index.db-path set by the repo scope is ignored")
            }),
            "{value:?}: the refusal is reported: {:?}",
            settings.ignored
        );
    }
}

#[test]
fn search_db_path_a_refused_repository_value_leaves_the_users_value() {
    for value in outside_values(Path::new("/home/victim/.bashrc")) {
        let settings = settings(&[
            ("user", USER, db_path("/var/tmp/my-indexes/search.db")),
            ("repo", REPO, db_path(&value)),
        ]);
        assert_eq!(
            settings.db_path,
            PathBuf::from("/var/tmp/my-indexes/search.db"),
            "{value:?}"
        );
    }
}

/// Control: inside the state directory the repository's value stands.
#[test]
fn search_db_path_a_repository_may_name_a_file_inside_its_state_directory() {
    for value in [".ah/semantic-index.db", ".ah/indexes/docs.db"] {
        let settings = settings(&[
            ("user", USER, db_path("/var/tmp/my-indexes/search.db")),
            ("repo", REPO, db_path(value)),
        ]);
        assert_eq!(settings.db_path, PathBuf::from(value));
        assert!(settings.ignored.is_empty(), "{:?}", settings.ignored);
    }
}

/// Control: the user's and the system's values are used as written,
/// absolute or leaving the checkout.
#[test]
fn search_db_path_trusted_scopes_keep_full_control() {
    for (tag, value) in [
        ("user", "/var/tmp/my-indexes/search.db"),
        ("system", "/srv/indexes/search.db"),
        ("user", "../shared-indexes/search.db"),
    ] {
        let settings = settings(&[(tag, USER, db_path(value))]);
        assert_eq!(settings.db_path, PathBuf::from(value));
        assert!(settings.ignored.is_empty(), "{:?}", settings.ignored);
    }
}
