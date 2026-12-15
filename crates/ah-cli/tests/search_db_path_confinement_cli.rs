// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search` keeps a cloned repository's index inside the repository's
//! state directory (`specs/Semantic-Index.md` § Configuration; issue SEC-564).
//!
//! The repository's own `.agents/config.toml` may name a `db-path` only
//! inside `.ah/` (the tests that set one name the checkout with `--repo`, the
//! repository whose layers are read), and a committed link at `.ah`, below it
//! or at a side file SQLite keeps is refused, and a planted rollback journal
//! removed, for the default index too, so
//! `ah search reindex --rebuild`, which deletes the index and creates it
//! again, cannot overwrite or delete a file outside the checkout. The
//! library's tests (`ah-semantic-index/tests/search_db_path_*.rs`) cover the
//! rules; these run the real `ah` on a real checkout to show `ah search`
//! goes through them.
//!
//! # Mocks
//!
//! None. The real `ah` binary in a real `git init` checkout beside a
//! directory standing for the user's other files. The embedding provider is
//! off (`embedding-provider = "none"`): the tests are about where the index
//! is.

#![cfg(unix)]

use ah_process_output::ReliableOutput as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;

/// A test's log file: each command's full output, its path printed only
/// when the test fails.
struct Log(PathBuf);

impl Log {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.log"));
        std::fs::write(&path, "").unwrap();
        Self(path)
    }

    fn command(&self, what: &str, output: &Output) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
        writeln!(
            f,
            "$ {what}\n{}\n--- stdout\n{}\n--- stderr\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .unwrap();
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

/// A checkout (`repo`, with one spec) beside the user's files (`home`).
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
        std::fs::write(
            repo.join("specs/Harbour.md"),
            "# Harbour\n\n## Moorings\n\nBoats moor at numbered berths along the quay.\n",
        )
        .unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .reliable_output()
            .unwrap();
        assert!(init.status.success(), "git init");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("victim.txt"), "the user's file\n").unwrap();
        std::fs::write(home.join("semantic-index.db"), "not an index\n").unwrap();
        Self {
            _dir: dir,
            repo,
            home,
        }
    }

    /// Commit `text` as the repository's `.agents/config.toml`.
    fn write_repo_config(&self, text: &str) {
        std::fs::create_dir_all(self.repo.join(".agents")).unwrap();
        std::fs::write(self.repo.join(".agents/config.toml"), text).unwrap();
    }

    /// Every file under `home` with its content.
    fn home_listing(&self) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(&self.home)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let content = std::fs::read(entry.path()).unwrap_or_default();
                (entry.file_name().to_string_lossy().into_owned(), content)
            })
            .collect()
    }

    /// `ah search <args>` in the checkout, with an `ah` home of its own.
    fn ah_search(&self, log: &Log, args: &[&str]) -> Output {
        self.run_ah_search(log, false, args)
    }

    /// [`Fixture::ah_search`], naming the checkout with `--repo`: the
    /// repository whose own layers (`.agents/config.toml`) are read.
    fn ah_search_in_repo(&self, log: &Log, args: &[&str]) -> Output {
        self.run_ah_search(log, true, args)
    }

    fn run_ah_search(&self, log: &Log, name_repo: bool, args: &[&str]) -> Output {
        let ah_home = self.home.parent().unwrap().join("ah-home");
        std::fs::create_dir_all(&ah_home).unwrap();
        let config = ah_home.join("search.toml");
        std::fs::write(&config, "[semantic-index]\nembedding-provider = \"none\"\n").unwrap();
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        if name_repo {
            command.arg("--repo").arg(&self.repo);
        }
        let output = command
            .arg("--config")
            .arg(&config)
            .arg("search")
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &ah_home)
            .env("AH_HOME", ah_home.join(".ah"))
            .env("XDG_CONFIG_HOME", ah_home.join(".config"))
            .env("XDG_CACHE_HOME", ah_home.join(".cache"))
            .env("XDG_STATE_HOME", ah_home.join(".local/state"))
            .env("XDG_DATA_HOME", ah_home.join(".local/share"))
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1")
            .reliable_output()
            .unwrap();
        log.command(&format!("ah search {}", args.join(" ")), &output);
        output
    }
}

#[test]
fn search_rebuild_refuses_a_committed_state_directory_link() {
    let log = Log::new("search_rebuild_refuses_a_committed_state_directory_link");
    let fixture = Fixture::new();
    std::os::unix::fs::symlink(&fixture.home, fixture.repo.join(".ah")).unwrap();
    let before = fixture.home_listing();
    for args in [
        &["reindex", "--rebuild"][..],
        &["--mode", "keyword", "moorings"][..],
    ] {
        let output = fixture.ah_search(&log, args);
        assert!(!output.status.success(), "{args:?} is refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(".ah is a symbolic link"),
            "{args:?}: {stderr}"
        );
        assert_eq!(
            fixture.home_listing(),
            before,
            "{args:?}: nothing outside changed"
        );
    }
}

#[test]
fn search_rebuild_ignores_a_repository_db_path_outside_its_state_directory() {
    let log = Log::new("search_rebuild_ignores_a_repository_db_path_outside_its_state_directory");
    // Both reach `home/victim.txt`: by its absolute path, and from the
    // checkout by `..`.
    let values: [fn(&Fixture) -> String; 2] = [
        |fixture| fixture.home.join("victim.txt").display().to_string(),
        |_| "../home/victim.txt".to_string(),
    ];
    for value_of in values {
        let fixture = Fixture::new();
        let value = value_of(&fixture);
        fixture.write_repo_config(&format!("[semantic-index]\ndb-path = {value:?}\n"));
        let before = fixture.home_listing();
        let output = fixture.ah_search_in_repo(&log, &["reindex", "--rebuild"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{value:?}: {stderr}");
        assert!(
            stderr.contains("warning: semantic-index.db-path set by the repo scope is ignored"),
            "{value:?}: {stderr}"
        );
        assert_eq!(
            fixture.home_listing(),
            before,
            "{value:?}: nothing outside changed"
        );
        assert!(
            fixture.repo.join(".ah/semantic-index.db").is_file(),
            "{value:?}: the default index is built instead"
        );
    }
}

/// Control: the repository's own place inside `.ah/` is used, and searched.
#[test]
fn search_with_a_repository_db_path_inside_its_state_directory_builds_there() {
    let log = Log::new("search_with_a_repository_db_path_inside_its_state_directory_builds_there");
    let fixture = Fixture::new();
    fixture.write_repo_config("[semantic-index]\ndb-path = \".ah/indexes/docs.db\"\n");
    let output =
        fixture.ah_search_in_repo(&log, &["--mode", "keyword", "--format", "json", "moorings"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("specs/Harbour.md"));
    assert!(fixture.repo.join(".ah/indexes/docs.db").is_file());
    let output = fixture.ah_search_in_repo(&log, &["reindex", "--rebuild"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fixture.repo.join(".ah/indexes/docs.db").is_file());
}

/// With no configuration at all, the default index sits in the checkout's
/// `.ah/`, which the checkout's content decides too: a link where SQLite keeps
/// the database's `-wal`, `-shm` or `-journal` file is refused, and SQLite
/// writes nothing through it.
///
/// Falsifying mutation: `members` opening the repository's index by its
/// joined path (`IndexDb::at(root.join(&settings.db_path))` for
/// `settings.index_db(root)`) — SQLite follows the link and writes the file
/// outside.
#[test]
fn search_refuses_a_linked_side_file_of_the_default_index() {
    let log = Log::new("search_refuses_a_linked_side_file_of_the_default_index");
    for suffix in ["-wal", "-shm", "-journal"] {
        let fixture = Fixture::new();
        let side = format!(".ah/semantic-index.db{suffix}");
        std::fs::create_dir_all(fixture.repo.join(".ah")).unwrap();
        std::os::unix::fs::symlink(fixture.home.join("victim.txt"), fixture.repo.join(&side))
            .unwrap();
        let before = fixture.home_listing();
        let output = fixture.ah_search(&log, &["reindex", "--rebuild"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{suffix}: refused: {stderr}");
        assert!(
            stderr.contains(&format!("{side} is a symbolic link")),
            "{suffix}: {stderr}"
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
/// (<https://www.sqlite.org/fileformat2.html#the_rollback_journal>). The
/// library's tests (`ah-semantic-index/tests/search_db_path_confinement.rs`)
/// build the same journal.
fn hot_journal(page_size: u32, pages: u32, super_journal: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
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

/// With no configuration at all, a checkout can commit a default index and a
/// rollback journal beside it that SQLite takes for one a crash left behind,
/// naming a file of the user's as its super-journal: SQLite plays a journal
/// back before it reads the database, and then deletes the super-journal it
/// names, wherever it is. `ah search` removes the journal before SQLite opens
/// the index, so the user's file stays.
///
/// Falsifying mutation: as for
/// `search_refuses_a_linked_side_file_of_the_default_index` — opened by its
/// joined path, SQLite plays the journal back and deletes `home/victim.txt`.
#[test]
fn search_removes_a_planted_rollback_journal_of_the_default_index() {
    let log = Log::new("search_removes_a_planted_rollback_journal_of_the_default_index");
    let fixture = Fixture::new();
    let database = fixture.repo.join(".ah/semantic-index.db");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let (page_size, pages) = rollback_mode_database(&database);
    let journal = fixture.repo.join(".ah/semantic-index.db-journal");
    std::fs::write(
        &journal,
        hot_journal(page_size, pages, &fixture.home.join("victim.txt")),
    )
    .unwrap();
    let before = fixture.home_listing();
    let output = fixture.ah_search(&log, &["--mode", "keyword", "moorings"]);
    assert_eq!(
        fixture.home_listing(),
        before,
        "nothing outside changed: the file the journal names is still there ({})",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!journal.exists(), "the planted journal is gone");
}
