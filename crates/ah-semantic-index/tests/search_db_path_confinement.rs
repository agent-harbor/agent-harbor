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
//! The daemon reads a workspace's index too, which an agent can write:
//! `query_index_in_process`, what the foreign-database helper runs for
//! `/semantic-search`, its status and the Manager prompt. The `search_query_`
//! tests send it the request those callers send
//! (`<workspace>/.ah/semantic-index.db`) and check that it follows no link,
//! reads nothing outside a state directory, leaves a planted journal alone,
//! and writes nothing: not the database, not beside it, not its schema. Their
//! control reads an index in the state directory, also while `ah search`
//! holds it open.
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
    DocType, DocumentMeta, IndexQueryAnswer, IndexQueryRequest, QueryOptions, SearchMode,
    SemanticIndex as _, SqliteSemanticIndex, query_index_in_process,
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

// The daemon's query of a workspace's index (`query_index_in_process`).

/// The text of an index outside the checkout, which a query that followed a
/// link, or read outside a state directory, would return.
const OUTSIDE_SECRET: &str = "The user's private notes: kittiwake larboard.";

/// A document `id` of the checkout.
fn document(id: &str) -> DocumentMeta {
    DocumentMeta {
        id: id.into(),
        source_path: id.into(),
        doc_type: DocType::Spec,
        title: id.into(),
        last_modified: "2026-12-11T00:00:00Z".into(),
        tags: Vec::new(),
    }
}

/// A real index at `path` holding the document `id` with `text`, closed as
/// `ah search` leaves one: WAL mode, nothing beside it.
async fn real_index(path: &Path, id: &str, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let index = SqliteSemanticIndex::open(path).await.unwrap();
    index.index_document(&document(id), text).await.unwrap();
}

/// The repository's own index, made as `ah search` makes it, holding
/// `specs/Harbour.md`; its path.
async fn repository_index(fixture: &Fixture) -> PathBuf {
    let db = settings("", "").index_db(&fixture.repo);
    let index = db.open().await.unwrap();
    index
        .index_document(
            &document("specs/Harbour.md"),
            "# Harbour\n\nBoats moor at numbered berths.\n",
        )
        .await
        .unwrap();
    db.path().to_path_buf()
}

/// What the daemon's helper runs for `/semantic-search` of `text` in the
/// index the request names `db_path`.
async fn query(db_path: &Path, text: &str) -> ah_semantic_index::Result<IndexQueryAnswer> {
    query_index_in_process(IndexQueryRequest {
        db_path: db_path.to_path_buf(),
        query: Some(text.into()),
        options: QueryOptions {
            limit: Some(5),
            mode: SearchMode::Keyword,
            ..Default::default()
        },
        embedding: None,
    })
    .await
}

/// Query `db_path` and require the query to be refused, naming `reason`.
async fn assert_query_refused(db_path: &Path, reason: &str, log: &Log) {
    let error = query(db_path, "kittiwake larboard berths")
        .await
        .expect_err(&format!("the query of {} is refused", db_path.display()));
    log.write(&format!("{}: {error}", db_path.display()));
    assert!(
        error.to_string().contains(reason),
        "the refusal names {reason:?}: {error}"
    );
}

/// Every entry below `dir` with its bytes (a link's target), so that a
/// file created, written or removed anywhere below it shows.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut entries = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(&path).unwrap();
            entries.insert(path, target.as_os_str().as_bytes().to_vec());
        } else if kind.is_dir() {
            entries.extend(tree(&path));
            entries.insert(path, b"<dir>".to_vec());
        } else {
            let bytes = std::fs::read(&path).unwrap();
            entries.insert(path, bytes);
        }
    }
    entries
}

/// Require `after` to be `before` ([`tree`]), naming every entry that was
/// created, written or removed.
fn assert_unchanged(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
    what: &str,
) {
    let changed: std::collections::BTreeSet<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    assert!(
        changed.is_empty(),
        "{what}: created, written or removed: {changed:?}"
    );
}

/// The file SQLite keeps beside `db` with `suffix`.
fn side_file(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// The schema of the database at `path`, its `sqlite_master` rows and
/// `user_version`, read as an immutable snapshot, which opens no file beside
/// it (<https://www.sqlite.org/uri.html#uriimmutable>).
fn schema(path: &Path) -> (Vec<(String, String, Option<String>)>, i64) {
    let mut uri = url::Url::from_file_path(path).unwrap();
    uri.set_query(Some("mode=ro&immutable=1"));
    let conn = rusqlite::Connection::open_with_flags(
        uri.as_str(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap();
    let rows = conn
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let version = conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    (rows, version)
}

/// Remove the checkout's state directory, a link or a directory.
fn remove_state_dir(fixture: &Fixture) {
    let state_dir = fixture.repo.join(".ah");
    match std::fs::symlink_metadata(&state_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::remove_file(&state_dir),
        Ok(_) => std::fs::remove_dir_all(&state_dir),
        Err(_) => Ok(()),
    }
    .unwrap();
}

/// A checkout can commit `.ah`, a directory below it or the database as a
/// link to a real index outside it. The daemon's query of the workspace's
/// index follows none of them: each is refused, naming the link, and nothing
/// outside is read or changed.
#[tokio::test]
async fn search_query_refuses_an_index_reached_through_a_link() {
    let log = Log::new("search_query_refuses_an_index_reached_through_a_link");
    let fixture = Fixture::new();
    let outside_dir = fixture.home.join("other/.ah");
    real_index(
        &outside_dir.join("semantic-index.db"),
        "notes.md",
        OUTSIDE_SECRET,
    )
    .await;
    let before = tree(&fixture.home);
    let state_dir = fixture.repo.join(".ah");
    for (link, target, request, reason) in [
        (
            ".ah",
            outside_dir.clone(),
            ".ah/semantic-index.db",
            ".ah is a symbolic link",
        ),
        (
            ".ah/cache",
            outside_dir.clone(),
            ".ah/cache/semantic-index.db",
            ".ah/cache is a symbolic link",
        ),
        (
            ".ah/semantic-index.db",
            outside_dir.join("semantic-index.db"),
            ".ah/semantic-index.db",
            ".ah/semantic-index.db is a symbolic link",
        ),
    ] {
        remove_state_dir(&fixture);
        if link != ".ah" {
            std::fs::create_dir_all(&state_dir).unwrap();
        }
        symlink(&target, fixture.repo.join(link)).unwrap();
        assert_query_refused(&fixture.repo.join(request), reason, &log).await;
        assert_unchanged(
            &before,
            &tree(&fixture.home),
            &format!("{link}: nothing outside changed"),
        );
        assert!(
            std::fs::symlink_metadata(fixture.repo.join(link))
                .unwrap()
                .file_type()
                .is_symlink(),
            "{link}: the refusal leaves the checkout's link alone"
        );
    }
}

/// A link where SQLite keeps the index's `-wal`, `-shm` or `-journal` file
/// is refused, naming it, and what it names is untouched.
#[tokio::test]
async fn search_query_refuses_a_linked_sqlite_side_file() {
    let log = Log::new("search_query_refuses_a_linked_sqlite_side_file");
    let fixture = Fixture::new();
    for suffix in ["-wal", "-shm", "-journal"] {
        remove_state_dir(&fixture);
        let db_path = repository_index(&fixture).await;
        let before = tree(&fixture.home);
        let side = format!(".ah/semantic-index.db{suffix}");
        symlink(fixture.home.join(".bashrc"), fixture.repo.join(&side)).unwrap();
        assert_query_refused(&db_path, &format!("{side} is a symbolic link"), &log).await;
        assert_unchanged(
            &before,
            &tree(&fixture.home),
            &format!("{suffix}: nothing outside changed"),
        );
    }
}

/// A request that names a database outside every state directory, or
/// climbs out of one with `..`, is refused before anything is opened,
/// though a real index is there; and a query of an index that does not
/// exist creates none.
#[tokio::test]
async fn search_query_refuses_an_index_outside_a_state_directory() {
    let log = Log::new("search_query_refuses_an_index_outside_a_state_directory");
    let fixture = Fixture::new();
    real_index(&fixture.home.join("notes.db"), "notes.md", OUTSIDE_SECRET).await;
    real_index(
        &fixture.home.join("other/.ah/semantic-index.db"),
        "notes.md",
        OUTSIDE_SECRET,
    )
    .await;
    std::fs::create_dir_all(fixture.repo.join(".ah")).unwrap();
    let before = tree(fixture.repo.parent().unwrap());
    for (request, reason) in [
        (
            fixture.home.join("notes.db"),
            "it is not inside a workspace's state directory `.ah/`",
        ),
        (
            fixture.repo.join(".ah/../../home/other/.ah/semantic-index.db"),
            "a `..` in its path",
        ),
        (fixture.repo.join(".ah"), "names no file inside"),
        (
            fixture.repo.join(".ah/semantic-index.db"),
            "Index not found",
        ),
        (
            fixture.repo.join("missing/.ah/semantic-index.db"),
            "Index not found",
        ),
    ] {
        assert_query_refused(&request, reason, &log).await;
        assert_unchanged(
            &before,
            &tree(fixture.repo.parent().unwrap()),
            &format!(
                "{}: nothing was created, written or removed",
                request.display()
            ),
        );
    }
}

/// The page size and the page count of the database file at `path`, from
/// its header (<https://www.sqlite.org/fileformat.html#the_database_header>).
fn page_size_and_count(path: &Path) -> (u32, u32) {
    let bytes = std::fs::read(path).unwrap();
    let page_size = match u16::from_be_bytes([bytes[16], bytes[17]]) {
        1 => 65536,
        size => u32::from(size),
    };
    (page_size, u32::try_from(bytes.len()).unwrap() / page_size)
}

/// A checkout can commit a database with a hot rollback journal beside it
/// that names the user's `.bashrc` as its super-journal: SQLite plays a
/// journal back before it reads the database, and then deletes the
/// super-journal it names. The daemon's query neither plays it back nor
/// removes it: the query is refused, naming the journal, and the journal,
/// the database and the user's file are byte for byte what they were;
/// beside a planted database and beside a real index.
#[tokio::test]
async fn search_query_leaves_a_planted_rollback_journal_alone() {
    let log = Log::new("search_query_leaves_a_planted_rollback_journal_alone");
    for real in [false, true] {
        let fixture = Fixture::new();
        let database = fixture.repo.join(".ah/semantic-index.db");
        let (page_size, pages) = if real {
            repository_index(&fixture).await;
            page_size_and_count(&database)
        } else {
            std::fs::create_dir_all(database.parent().unwrap()).unwrap();
            rollback_mode_database(&database)
        };
        std::fs::write(
            side_file(&database, "-journal"),
            hot_journal(page_size, pages, &fixture.home.join(".bashrc")),
        )
        .unwrap();
        let before = tree(fixture.repo.parent().unwrap());
        assert_query_refused(&database, ".ah/semantic-index.db-journal", &log).await;
        assert_unchanged(
            &before,
            &tree(fixture.repo.parent().unwrap()),
            &format!(
                "real index {real}: the file the journal names, the journal and the database are \
             as they were"
            ),
        );
    }
}

/// The daemon's query only reads. The index file is byte for byte what it
/// was, no `-wal`, `-shm` or `-journal` is left beside it (nor anything else
/// anywhere in the checkout), and its schema is unchanged: for an index as
/// `ah search` leaves one (WAL mode, closed), and for one the checkout shaped
/// so that opening it to write would change it, in rollback-journal mode
/// (which such an open switches to WAL) and without the vocabulary table
/// (which it creates). Both answer the query.
#[tokio::test]
async fn search_query_never_writes_the_index() {
    let log = Log::new("search_query_never_writes_the_index");
    for shaped in [false, true] {
        let fixture = Fixture::new();
        let db_path = repository_index(&fixture).await;
        if shaped {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let mode: String =
                conn.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0)).unwrap();
            assert_eq!(mode, "delete");
            conn.execute_batch("DROP TABLE vocabulary;").unwrap();
        }
        let before = tree(fixture.repo.parent().unwrap());
        let schema_before = schema(&db_path);
        let answer = query(&db_path, "numbered berths").await;
        log.write(&format!("shaped {shaped}: {answer:?}"));
        let answer = answer.unwrap();
        assert_eq!(answer.document_count, 1, "shaped {shaped}");
        assert_eq!(answer.results[0].document.id, "specs/Harbour.md");
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(
                std::fs::symlink_metadata(side_file(&db_path, suffix)).is_err(),
                "shaped {shaped}: no {suffix} beside the index"
            );
        }
        assert_unchanged(
            &before,
            &tree(fixture.repo.parent().unwrap()),
            &format!(
                "shaped {shaped}: the index is byte for byte what it was, and nothing was created \
             or removed"
            ),
        );
        assert_eq!(schema(&db_path), schema_before, "shaped {shaped}");
    }
}

/// Control: the daemon's query reads a workspace's index inside its state
/// directory, the default place and a repository's own, also in a checkout
/// reached through a link of the user's; and while `ah search` holds the
/// index open with a document still only in its write-ahead log, which the
/// query reads (through the writer's `-shm`) without writing the log, and
/// the writer goes on writing.
///
/// The `-shm` is not compared: SQLite shares one mapping of it between the
/// connections of a process, so a reader in the writer's own process marks
/// its read in the writer's read-write mapping. The daemon's reader is the
/// foreign-database helper, another process, where `readonly_shm` maps the
/// file read-only.
#[tokio::test]
async fn search_query_reads_an_index_inside_the_state_directory() {
    let log = Log::new("search_query_reads_an_index_inside_the_state_directory");
    let fixture = Fixture::new();
    let via = fixture.repo.with_file_name("via-link");
    symlink(&fixture.repo, &via).unwrap();
    for (repo_value, relative) in [
        ("", ".ah/semantic-index.db"),
        ("db-path = \".ah/indexes/docs.db\"", ".ah/indexes/docs.db"),
    ] {
        let db = settings("", repo_value).index_db(&fixture.repo);
        let writer = db.open().await.unwrap();
        writer
            .index_document(
                &document("specs/Harbour.md"),
                "# Harbour\n\nBoats moor at numbered berths.\n",
            )
            .await
            .unwrap();
        drop(writer);
        for root in [&fixture.repo, &via] {
            let answer = query(&root.join(relative), "numbered berths").await;
            log.write(&format!("{relative} in {}: {answer:?}", root.display()));
            let answer = answer.unwrap();
            assert_eq!(answer.document_count, 1, "{relative}");
            assert_eq!(answer.results[0].document.id, "specs/Harbour.md");
        }

        let writer = db.open().await.unwrap();
        writer
            .index_document(
                &document("specs/Lighthouse.md"),
                "# Lighthouse\n\nThe lamp turns every ten seconds.\n",
            )
            .await
            .unwrap();
        let wal = side_file(db.path(), "-wal");
        let logged = std::fs::read(&wal).unwrap();
        let answer = query(db.path(), "lamp turns").await;
        log.write(&format!("{relative} while written: {answer:?}"));
        let answer = answer.unwrap();
        assert_eq!(
            answer.document_count, 2,
            "{relative}: the document in the log is read"
        );
        assert_eq!(answer.results[0].document.id, "specs/Lighthouse.md");
        assert!(
            std::fs::read(&wal).unwrap() == logged,
            "{relative}: the query did not write the writer's -wal"
        );
        writer
            .index_document(&document("specs/Tides.md"), "# Tides\n\nTables.\n")
            .await
            .unwrap();
        assert_eq!(writer.document_count().await.unwrap(), 3);
    }
}
