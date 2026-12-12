// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository's index is found, opened and removed only inside the
//! repository's state directory, never through a link
//! (`ah_semantic_index::index_db`; `specs/Semantic-Index.md` §
//! Configuration).
//!
//! A cloned repository can commit `.ah`, a directory under it, the database
//! or SQLite's side files as symbolic links to anywhere. `ah search` opens
//! and writes the index, and `ah search reindex --rebuild` deletes it, so
//! following such a link would let the repository overwrite or delete any
//! file the user can write. Each test builds a real checkout with real links
//! next to a directory standing for the rest of the user's files, runs the
//! open, the existence check and the removal `ah search` runs, and checks
//! that the outside directory is byte for byte what it was. The controls
//! show the index working inside the state directory, and a trusted scope's
//! path used as written, links included.
//!
//! # Mocks
//!
//! None: real directories, files, links and SQLite databases.

#![cfg(unix)]

mod common;

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
use ah_semantic_index::index_db::IndexDb;
use ah_semantic_index::settings::{ProcessSecrets, SearchSettings};
use ah_semantic_index::{DocType, DocumentMeta, SemanticIndex as _};
use common::Log;
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

/// A checkout (`repo`) beside the user's other files (`home`).
struct Fixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let home = dir.path().join("home");
        std::fs::create_dir_all(repo.join("specs")).unwrap();
        std::fs::write(repo.join("specs/Harbour.md"), "# Harbour\n\nBoats moor.\n").unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".bashrc"), "export PATH=precious\n").unwrap();
        std::fs::write(
            home.join("semantic-index.db"),
            "not an index, the user's file\n",
        )
        .unwrap();
        Self {
            _dir: dir,
            repo,
            home,
        }
    }

    /// Every entry under `home`, with its content (a link's target).
    fn home_listing(&self) -> BTreeMap<String, String> {
        let mut listing = BTreeMap::new();
        for entry in std::fs::read_dir(&self.home).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let content = if kind.is_symlink() {
                format!("-> {}", std::fs::read_link(entry.path()).unwrap().display())
            } else if kind.is_dir() {
                "<dir>".to_string()
            } else {
                String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap()).into_owned()
            };
            listing.insert(entry.file_name().to_string_lossy().into_owned(), content);
        }
        listing
    }
}

/// The settings of a repository layer with `repo` and a user layer with
/// `user` (TOML lines of `[semantic-index]`, empty for none).
fn settings(user: &str, repo: &str) -> SearchSettings {
    let mut layers = Vec::new();
    for (tag, tier, body) in [
        ("user", ConfigScopeTier::Configured, user),
        ("repo", ConfigScopeTier::Untrusted, repo),
    ] {
        let text = format!("[semantic-index]\nembedding-provider = \"none\"\n{body}\n");
        let document = serde_json::to_value(toml::from_str::<toml::Value>(&text).unwrap()).unwrap();
        layers.push(
            SemanticIndexLayer::from_layer_document(ScopeRef::new(tag, tier), &document)
                .unwrap()
                .unwrap(),
        );
    }
    SearchSettings::from_config(
        &resolve_semantic_index(&layers, &Default::default()),
        &ProcessSecrets,
    )
    .unwrap()
}

/// Run what `ah search` and `ah search reindex --rebuild` run on `db`, and
/// require each to be refused, naming `reason`; return the messages.
async fn assert_every_access_refused(db: &IndexDb, reason: &str, log: &Log) {
    let exists = db.exists();
    let removed = db.remove();
    let opened = db.open().await.map(|_| ());
    for (what, result) in [
        ("exists", exists.map(|_| ())),
        ("remove", removed.map(|_| ())),
        ("open", opened),
    ] {
        let error = result.expect_err(&format!("{what} of {} is refused", db.path().display()));
        log.write(&format!("{what}: {error}"));
        assert!(
            error.to_string().contains(reason),
            "{what}: the refusal names {reason:?}: {error}"
        );
    }
}

#[tokio::test]
async fn search_index_db_refuses_a_state_directory_that_is_a_link() {
    let log = Log::new("search_index_db_refuses_a_state_directory_that_is_a_link");
    let fixture = Fixture::new();
    // `.ah` -> the user's home: the default index would be
    // `home/semantic-index.db`, and with the repository's `db-path` any file
    // there.
    symlink(&fixture.home, fixture.repo.join(".ah")).unwrap();
    let before = fixture.home_listing();
    for repo_value in ["", "db-path = \".ah/.bashrc\""] {
        let settings = settings("", repo_value);
        let db = settings.index_db(&fixture.repo);
        assert!(db.is_confined(), "{repo_value:?}");
        assert_every_access_refused(&db, ".ah is a symbolic link", &log).await;
        assert_eq!(
            fixture.home_listing(),
            before,
            "{repo_value:?}: nothing outside changed"
        );
    }
}

#[tokio::test]
async fn search_index_db_refuses_a_link_below_the_state_directory() {
    let log = Log::new("search_index_db_refuses_a_link_below_the_state_directory");
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.repo.join(".ah")).unwrap();
    symlink(&fixture.home, fixture.repo.join(".ah/cache")).unwrap();
    let before = fixture.home_listing();
    for repo_value in [
        "db-path = \".ah/cache/.bashrc\"",
        "db-path = \".ah/cache/new.db\"",
    ] {
        let db = settings("", repo_value).index_db(&fixture.repo);
        assert_every_access_refused(&db, ".ah/cache is a symbolic link", &log).await;
        assert_eq!(
            fixture.home_listing(),
            before,
            "{repo_value:?}: nothing outside changed"
        );
    }
}

#[tokio::test]
async fn search_index_db_refuses_a_database_that_is_a_link() {
    let log = Log::new("search_index_db_refuses_a_database_that_is_a_link");
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.repo.join(".ah")).unwrap();
    let before = fixture.home_listing();
    // To an existing file, and dangling: SQLite would create the target.
    for target in [
        fixture.home.join(".bashrc"),
        fixture.home.join("created.db"),
    ] {
        let link = fixture.repo.join(".ah/semantic-index.db");
        let _ = std::fs::remove_file(&link);
        symlink(&target, &link).unwrap();
        let db = settings("", "").index_db(&fixture.repo);
        assert_every_access_refused(&db, ".ah/semantic-index.db is a symbolic link", &log).await;
        assert_eq!(
            fixture.home_listing(),
            before,
            "{}: nothing outside changed",
            target.display()
        );
        assert!(
            std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
            "the refusal leaves the checkout's link alone too"
        );
    }
}

#[tokio::test]
async fn search_index_db_refuses_a_linked_sqlite_side_file() {
    let log = Log::new("search_index_db_refuses_a_linked_sqlite_side_file");
    let fixture = Fixture::new();
    let before = fixture.home_listing();
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_dir_all(fixture.repo.join(".ah"));
        std::fs::create_dir_all(fixture.repo.join(".ah")).unwrap();
        let side = format!(".ah/semantic-index.db{suffix}");
        symlink(fixture.home.join(".bashrc"), fixture.repo.join(&side)).unwrap();
        let db = settings("", "").index_db(&fixture.repo);
        let error = db
            .open()
            .await
            .map(|_| ())
            .expect_err(&format!("an index beside a linked {suffix} is refused"));
        log.write(&format!("{suffix}: {error}"));
        assert!(
            error.to_string().contains(&format!("{side} is a symbolic link")),
            "{error}"
        );
        assert_eq!(
            fixture.home_listing(),
            before,
            "{suffix}: nothing outside changed"
        );
    }
}

#[tokio::test]
async fn search_index_db_refuses_a_file_where_the_state_directory_goes() {
    let log = Log::new("search_index_db_refuses_a_file_where_the_state_directory_goes");
    let fixture = Fixture::new();
    std::fs::write(fixture.repo.join(".ah"), "a file").unwrap();
    let db = settings("", "").index_db(&fixture.repo);
    assert_every_access_refused(&db, ".ah is a regular file", &log).await;
}

/// The repository's `db-path` names a file outside: the value is ignored,
/// so what `--rebuild` removes and the search creates is the default index
/// in the state directory, and the user's files are untouched.
#[tokio::test]
async fn search_index_db_rebuild_with_a_hostile_db_path_stays_in_the_state_directory() {
    let log =
        Log::new("search_index_db_rebuild_with_a_hostile_db_path_stays_in_the_state_directory");
    let fixture = Fixture::new();
    let before = fixture.home_listing();
    for value in [
        fixture.home.join(".bashrc").display().to_string(),
        "../home/.bashrc".to_string(),
        ".ah/../../home/semantic-index.db".to_string(),
    ] {
        let settings = settings("", &format!("db-path = {value:?}"));
        log.write(&format!("{value:?}: {:?}", settings.ignored));
        let db = settings.index_db(&fixture.repo);
        assert_eq!(
            db.path(),
            fixture.repo.join(".ah/semantic-index.db"),
            "{value:?}"
        );
        // `ah search reindex --rebuild`: remove, then open and fill.
        db.remove().unwrap();
        let index = db.open().await.unwrap();
        assert_eq!(index.document_count().await.unwrap(), 0);
        drop(index);
        assert!(
            db.remove().unwrap(),
            "{value:?}: the rebuilt index is the default one"
        );
        assert_eq!(
            fixture.home_listing(),
            before,
            "{value:?}: nothing outside changed"
        );
    }
}

/// Control: a repository's own place inside the state directory, and the
/// default, are created, opened, used and removed.
#[tokio::test]
async fn search_index_db_opens_and_rebuilds_inside_the_state_directory() {
    let fixture = Fixture::new();
    let before = fixture.home_listing();
    for (repo_value, relative) in [
        ("", ".ah/semantic-index.db"),
        ("db-path = \".ah/indexes/docs.db\"", ".ah/indexes/docs.db"),
    ] {
        let db = settings("", repo_value).index_db(&fixture.repo);
        let file = fixture.repo.join(relative);
        assert_eq!(db.path(), file);
        assert!(!db.exists().unwrap());
        assert!(!db.remove().unwrap(), "nothing to remove yet");
        let index = db.open().await.unwrap();
        let meta = DocumentMeta {
            id: "specs/Harbour.md".into(),
            source_path: "specs/Harbour.md".into(),
            doc_type: DocType::Spec,
            title: "Harbour".into(),
            last_modified: "2026-12-11T00:00:00Z".into(),
            tags: Vec::new(),
        };
        index.index_document(&meta, "# Harbour\n\nBoats moor.\n").await.unwrap();
        assert_eq!(index.document_count().await.unwrap(), 1);
        drop(index);
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        assert!(db.exists().unwrap());
        // Reopening reads what was written.
        assert_eq!(db.open().await.unwrap().document_count().await.unwrap(), 1);
        assert!(db.remove().unwrap());
        assert!(!file.exists());
        assert!(!db.exists().unwrap());
    }
    assert_eq!(fixture.home_listing(), before);
}

/// Control: a path the user's own configuration names is used as written,
/// absolute and through a link of the user's, and the repository's
/// confinement does not apply to it.
#[tokio::test]
async fn search_index_db_from_a_trusted_scope_is_used_as_written() {
    let fixture = Fixture::new();
    let elsewhere = fixture.home.join("indexes");
    symlink(&fixture.home, fixture.home.join("via-link")).unwrap();
    for user_path in [
        elsewhere.join("user.db"),
        fixture.home.join("via-link/indexes/linked.db"),
    ] {
        let settings = settings(
            &format!("db-path = {:?}", user_path.display().to_string()),
            "",
        );
        let db = settings.index_db(&fixture.repo);
        assert!(!db.is_confined());
        assert_eq!(db.path(), user_path);
        let index = db.open().await.unwrap();
        assert_eq!(index.document_count().await.unwrap(), 0);
        drop(index);
        assert!(db.exists().unwrap());
        assert!(db.remove().unwrap());
        assert!(!user_path.exists());
    }
}
