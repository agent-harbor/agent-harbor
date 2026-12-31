// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository's index is found, opened and removed only inside the
//! repository's state directory, never through a link
//! (`ah_semantic_index::index_db`; `specs/Semantic-Index.md` §
//! Configuration).
//!
//! A cloned repository can commit `.ah`, a directory under it, the database
//! or SQLite's side files as symbolic links to anywhere, or a rollback
//! journal that names a file for SQLite to delete. `ah search` opens and
//! writes the index, and `ah search reindex --rebuild` deletes it, so
//! following such a link, or playing such a journal back, would let the
//! repository overwrite or delete any file the user can write. Each test
//! builds a real checkout with real links next to a directory standing for
//! the rest of the user's files, runs the open, the existence check and the
//! removal `ah search` runs, and checks that the outside directory is byte
//! for byte what it was. The controls show the index working inside the
//! state directory, also in a checkout reached through a link of the
//! user's, and a trusted scope's path used as written, links included.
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
use ah_semantic_index::{
    DocType, DocumentMeta, IndexQueryRequest, SemanticIndex as _, query_index_in_process,
    workspace_index,
};
use common::Log;
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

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

/// A database in SQLite's default rollback-journal mode at `path`, with a
/// table of the checkout's: its page size and its size in pages.
fn rollback_mode_database(path: &Path) -> (u32, u32) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("CREATE TABLE planted (x); INSERT INTO planted VALUES (1);")
        .unwrap();
    let page_size: u32 = conn.query_row("PRAGMA page_size", [], |row| row.get(0)).unwrap();
    let pages: u32 = conn.query_row("PRAGMA page_count", [], |row| row.get(0)).unwrap();
    (page_size, pages)
}

/// A rollback journal SQLite takes for one a crash left behind (a "hot"
/// journal) in a transaction over several databases, naming `super_journal`
/// as that transaction's super-journal: a header and no pages, then the
/// name, its length, its checksum and the journal's magic, laid out as
/// `writeSuperJournal` in `sqlite3.c` writes them
/// (<https://www.sqlite.org/fileformat2.html#the_rollback_journal>).
fn hot_journal(page_size: u32, pages: u32, super_journal: &Path) -> Vec<u8> {
    const MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    // SQLite's sector size on Unix; the header fills one sector.
    const SECTOR: u32 = 4096;
    let mut journal = Vec::new();
    journal.extend(MAGIC);
    // Page records in the segment, the checksum nonce, the database's size
    // before the transaction, the sector size and the page size.
    for field in [0, 0, pages, SECTOR, page_size] {
        journal.extend(field.to_be_bytes());
    }
    journal.resize(SECTOR as usize, 0);
    let name = super_journal.as_os_str().as_bytes();
    // The lock-byte page's number stands before the name.
    journal.extend((0x4000_0000 / page_size + 1).to_be_bytes());
    journal.extend(name);
    journal.extend(u32::try_from(name.len()).unwrap().to_be_bytes());
    let checksum = name.iter().fold(0u32, |sum, &byte| sum.wrapping_add(u32::from(byte)));
    journal.extend(checksum.to_be_bytes());
    journal.extend(MAGIC);
    journal
}

/// A checkout can commit a database with a rollback journal beside it that
/// SQLite takes for one a crash left behind, naming the user's `.bashrc` as
/// its super-journal: SQLite plays a journal back before it reads the
/// database, and then deletes the super-journal it names, wherever it is.
/// The journal is removed before SQLite opens the index.
#[tokio::test]
async fn search_index_db_removes_a_planted_rollback_journal() {
    let log = Log::new("search_index_db_removes_a_planted_rollback_journal");
    let fixture = Fixture::new();
    let before = fixture.home_listing();
    let database = fixture.repo.join(".ah/semantic-index.db");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let (page_size, pages) = rollback_mode_database(&database);
    let journal = fixture.repo.join(".ah/semantic-index.db-journal");
    std::fs::write(
        &journal,
        hot_journal(page_size, pages, &fixture.home.join(".bashrc")),
    )
    .unwrap();
    let db = settings("", "").index_db(&fixture.repo);
    let opened = db.open().await;
    log.write(&format!("open: {:?}", opened.as_ref().map(|_| ())));
    assert_eq!(
        fixture.home_listing(),
        before,
        "nothing outside changed: the file the journal names is still there"
    );
    let index = opened.unwrap();
    assert_eq!(index.document_count().await.unwrap(), 0);
    drop(index);
    assert!(!journal.exists(), "the planted journal is gone");
}

/// A server's query reads the workspace's index in the same way: a planted
/// journal is not played back, and a link is refused.
#[tokio::test]
async fn a_query_request_reads_the_index_in_the_state_directory() {
    let log = Log::new("a_query_request_reads_the_index_in_the_state_directory");
    let fixture = Fixture::new();
    let before = fixture.home_listing();
    let request = || IndexQueryRequest {
        workspace: fixture.repo.clone(),
        query: None,
        options: Default::default(),
        embedding: None,
    };
    let database = fixture.repo.join(".ah/semantic-index.db");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let (page_size, pages) = rollback_mode_database(&database);
    let journal = fixture.repo.join(".ah/semantic-index.db-journal");
    let named = fixture.home.join("semantic-index.db");
    std::fs::write(&journal, hot_journal(page_size, pages, &named)).unwrap();
    let answer = query_index_in_process(request()).await;
    log.write(&format!("planted journal: {answer:?}"));
    assert_eq!(fixture.home_listing(), before, "a planted journal");
    assert_eq!(answer.unwrap().document_count, 0);

    std::fs::remove_file(&database).unwrap();
    symlink(fixture.home.join("semantic-index.db"), &database).unwrap();
    let error = query_index_in_process(request()).await.expect_err("a link is refused");
    log.write(&format!("link: {error}"));
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert_eq!(fixture.home_listing(), before, "a link");

    let missing = fixture.repo.join("missing");
    assert!(!workspace_index(&missing).exists().unwrap());
    assert!(!workspace_index(&missing).remove().unwrap());
    assert!(!missing.exists(), "looking makes no folder");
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

/// Control: a checkout reached through a link of the user's (a linked home
/// or work directory) opens. The root is the caller's and is followed as
/// given; SQLite, told to follow no link anywhere in the name, is given the
/// root's canonical path.
#[tokio::test]
async fn search_index_db_opens_in_a_checkout_reached_through_a_link() {
    let fixture = Fixture::new();
    let via = fixture.repo.with_file_name("via-link");
    symlink(&fixture.repo, &via).unwrap();
    let db = settings("", "").index_db(&via);
    assert_eq!(db.path(), via.join(".ah/semantic-index.db"));
    let index = db.open().await.unwrap();
    assert_eq!(index.document_count().await.unwrap(), 0);
    drop(index);
    assert!(fixture.repo.join(".ah/semantic-index.db").is_file());
    assert!(db.remove().unwrap());
}

/// This thread's filesystem user switched to `nobody` while it lives, when
/// the tests run as root, who may write any file, so that file modes apply to
/// what this thread opens (setfsuid(2)). Another user is left as is.
#[cfg(target_os = "linux")]
struct AsNobody(Option<libc::uid_t>);

#[cfg(target_os = "linux")]
impl AsNobody {
    fn new() -> Self {
        const NOBODY: libc::uid_t = 65534;
        // SAFETY: `geteuid` and `setfsuid` read or set this thread's
        // credentials only.
        if unsafe { libc::geteuid() } != 0 {
            return Self(None);
        }
        // SAFETY: as above. `setfsuid` returns the previous value whether or
        // not it changed it, so a second call returns the value in force.
        let (previous, now) = unsafe { (libc::setfsuid(NOBODY), libc::setfsuid(NOBODY)) };
        assert_eq!(
            libc::uid_t::try_from(now).ok(),
            Some(NOBODY),
            "the filesystem user is nobody"
        );
        Self(libc::uid_t::try_from(previous).ok())
    }
}

#[cfg(target_os = "linux")]
impl Drop for AsNobody {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            // SAFETY: as in `new`.
            unsafe { libc::setfsuid(previous) };
        }
    }
}

/// An existing index the user cannot write is not opened for writing before
/// SQLite opens it (which SQLite then does for reading, as before the index
/// was confined): only a database that does not exist yet is created first.
/// The checks before SQLite's open run on this thread, as `nobody` when the
/// tests run as root; SQLite's own open runs on another.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn search_index_db_opens_an_existing_index_the_user_cannot_write() {
    use std::os::unix::fs::PermissionsExt as _;
    let log = Log::new("search_index_db_opens_an_existing_index_the_user_cannot_write");
    let fixture = Fixture::new();
    let db = settings("", "").index_db(&fixture.repo);
    drop(db.open().await.unwrap());
    let mode = |path: &Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    // The directories can be read by anyone; the database by its owner only.
    mode(fixture.repo.parent().unwrap(), 0o755);
    mode(&fixture.repo.join(".ah/semantic-index.db"), 0o444);
    let as_nobody = AsNobody::new();
    let opened = db.open().await;
    drop(as_nobody);
    log.write(&format!("open: {:?}", opened.as_ref().map(|_| ())));
    let index = opened.unwrap();
    assert_eq!(index.document_count().await.unwrap(), 0);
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
