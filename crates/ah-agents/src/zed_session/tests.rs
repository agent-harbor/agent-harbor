// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the Zed store readers over the synthetic stores of
//! [`super::fixture`]. No real Zed data is read.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::fixture::{self, LEGACY_THREAD_ID, LMDB_THREAD_IDS, THREAD_ID};
use super::lmdb::{LmdbError, LmdbFile};
use super::*;

/// A per-test log under `<temp>/ah-agents-test-logs/zed-session`, quiet
/// unless the test fails (`hint` names it).
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = std::env::temp_dir().join("ah-agents-test-logs/zed-session");
        std::fs::create_dir_all(&directory).expect("create the test log directory");
        let path = directory.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, format!("test={test_name}\n")).expect("create the test log");
        Self { path }
    }

    fn append(&self, content: impl AsRef<str>) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.path) {
            let _ = writeln!(file, "{}", content.as_ref());
        }
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// Every file under `dir` with its bytes and modification time, sorted.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("list a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let metadata = std::fs::metadata(&path).expect("stat a file");
                let modified = metadata.modified().expect("a modification time");
                files.push((
                    path.clone(),
                    std::fs::read(&path).expect("read a file"),
                    modified,
                ));
            }
        }
    }
    files.sort();
    files
}

#[test]
#[serial_test::parallel(env)]
fn store_files_follow_zeds_layouts() {
    let cases = [
        ("/z/threads/threads.db", Some(ZedStoreFile::ThreadsDatabase)),
        (
            "/z/threads/threads.db-wal",
            Some(ZedStoreFile::ThreadsDatabaseCompanion),
        ),
        (
            "/z/threads/threads-db.1.mdb/data.mdb",
            Some(ZedStoreFile::LegacyThreadsLmdb),
        ),
        (
            "/z/threads/threads-db.0.mdb/data.mdb",
            Some(ZedStoreFile::BincodeThreadsLmdb),
        ),
        (
            "/z/threads/threads-db.1.mdb/lock.mdb",
            Some(ZedStoreFile::LmdbLock),
        ),
        (
            "/c/conversations/Plan - 1.zed.json",
            Some(ZedStoreFile::TextThread),
        ),
        ("/z/db/0-stable/db.sqlite", None),
        ("/z/threads/other.db", None),
        ("/z/threads/threads-db.x.mdb/data.mdb", None),
    ];
    for (path, expected) in cases {
        assert_eq!(ZedStoreFile::of_path(Path::new(path)), expected, "{path}");
    }
    assert_eq!(
        ZedStoreFile::BincodeThreadsLmdb.unsupported_format(),
        Some("zed-bincode-thread")
    );
    for kind in [
        ZedStoreFile::ThreadsDatabase,
        ZedStoreFile::LegacyThreadsLmdb,
        ZedStoreFile::TextThread,
    ] {
        assert!(
            kind.is_session_source() && kind.unsupported_format().is_none(),
            "{kind:?}"
        );
    }
}

#[test]
#[serial_test::parallel(env)]
fn a_store_copied_elsewhere_is_known_by_its_first_bytes() {
    let log = TestLog::new("a_store_copied_elsewhere_is_known_by_its_first_bytes");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = fixture::write_threads_db(&dir.path().join("threads"));
    let lmdb = fixture::write_lmdb_store(&dir.path().join("threads"));
    let copies = dir.path().join("copies");
    std::fs::create_dir_all(&copies).expect("mkdir");
    std::fs::copy(&db, copies.join("a.db")).expect("copy");
    std::fs::copy(&lmdb, copies.join("b.mdb")).expect("copy");
    log.append(format!(
        "{:?}",
        std::fs::read_dir(&copies).map(|d| d.count())
    ));
    assert_eq!(
        ZedStoreFile::of_file(&copies.join("a.db")),
        Some(ZedStoreFile::ThreadsDatabase),
        "{}",
        log.hint()
    );
    assert_eq!(
        ZedStoreFile::of_file(&copies.join("b.mdb")),
        Some(ZedStoreFile::LegacyThreadsLmdb),
        "{}",
        log.hint()
    );
}

#[test]
#[serial_test::parallel(env)]
fn the_lmdb_reader_reads_named_entries_inline_and_in_overflow_pages() {
    let log = TestLog::new("the_lmdb_reader_reads_named_entries_inline_and_in_overflow_pages");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = fixture::write_lmdb_store(&dir.path().join("threads"));
    let file = LmdbFile::open(&path).expect("open the fixture");
    assert_eq!(file.main_database().entries, 1, "{}", log.hint());
    let threads = file.named_database("threads").expect("read").expect("a threads database");
    assert_eq!(threads.entries, 2, "{}", log.hint());
    assert_eq!(
        file.named_database("other").expect("read"),
        None,
        "{}",
        log.hint()
    );
    let entries = file.entries(threads).expect("entries");
    let ids: Vec<String> = entries.iter().map(|entry| lmdb_thread_id(&entry.key)).collect();
    log.append(format!(
        "ids={ids:?} sizes={:?}",
        entries.iter().map(|e| e.value_size()).collect::<Vec<_>>()
    ));
    let mut expected = LMDB_THREAD_IDS.map(str::to_string).to_vec();
    expected.sort();
    assert_eq!(ids, expected, "in key order: {}", log.hint());
    for entry in &entries {
        let value: Value =
            serde_json::from_slice(&file.value(entry).expect("a value")).expect("JSON");
        assert!(value["messages"].is_array(), "{}", log.hint());
    }
    assert!(
        entries.iter().any(|entry| entry.value_size() > 4096),
        "an overflow value: {}",
        log.hint()
    );
}

#[test]
#[serial_test::parallel(env)]
fn the_lmdb_reader_walks_a_branch_root_in_key_order() {
    let log = TestLog::new("the_lmdb_reader_walks_a_branch_root_in_key_order");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("data.mdb");
    let entries: Vec<(Vec<u8>, Vec<u8>)> = (0..300u32)
        .map(|n| {
            (
                fixture::bincode_key(&format!("thread-{n:04}")),
                format!("{{\"n\":{n}}}").into_bytes(),
            )
        })
        .collect();
    fixture::write_lmdb(&path, 4096, Some("threads"), &entries);
    let file = LmdbFile::open(&path).expect("open");
    let threads = file.named_database("threads").expect("read").expect("threads");
    let read = file.entries(threads).expect("entries");
    log.append(format!("{} entries", read.len()));
    assert_eq!(read.len(), 300, "{}", log.hint());
    let keys: Vec<Vec<u8>> = read.iter().map(|entry| entry.key.clone()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "{}", log.hint());
    assert_eq!(
        file.value(&read[299]).expect("value"),
        b"{\"n\":299}",
        "{}",
        log.hint()
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_damaged_lmdb_file_is_an_error_never_a_panic_or_a_hang() {
    let log = TestLog::new("a_damaged_lmdb_file_is_an_error_never_a_panic_or_a_hang");
    let dir = tempfile::tempdir().expect("tempdir");
    let good = fixture::write_lmdb_store(&dir.path().join("threads"));
    let bytes = std::fs::read(&good).expect("read");
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("write");
        path
    };
    // Not LMDB at all.
    let junk = write("junk.mdb", &[7u8; 8192]);
    assert!(
        matches!(LmdbFile::open(&junk), Err(LmdbError::NotLmdb(_))),
        "{}",
        log.hint()
    );
    // Cut after the meta pages: the trees point past the end.
    let cut = write("cut.mdb", &bytes[..2 * 4096]);
    let result = LmdbFile::open(&cut).and_then(|file| file.named_database("threads"));
    log.append(format!("cut: {result:?}"));
    assert!(
        matches!(result, Err(LmdbError::Corrupt { .. })),
        "{}",
        log.hint()
    );
    // A leaf whose node pointer leaves the page.
    let mut bad = bytes.clone();
    let leaf = 3 * 4096;
    bad[leaf + 16..leaf + 18].copy_from_slice(&u16::MAX.to_le_bytes());
    let bad = write("bad.mdb", &bad);
    let file = LmdbFile::open(&bad).expect("the metas are intact");
    let threads = file
        .named_database("threads")
        .expect("the main tree is intact")
        .expect("threads");
    let result = file.entries(threads);
    log.append(format!("bad node: {result:?}"));
    assert!(
        matches!(result, Err(LmdbError::Corrupt { .. })),
        "{}",
        log.hint()
    );
    // A branch page that names itself as its child.
    let mut cycle = vec![0u8; 0];
    let branch_dir = dir.path().join("cycle");
    let entries: Vec<(Vec<u8>, Vec<u8>)> = (0..300u32)
        .map(|n| (fixture::bincode_key(&format!("t{n:04}")), vec![b'x'; 8]))
        .collect();
    fixture::write_lmdb(
        &branch_dir.join("data.mdb"),
        4096,
        Some("threads"),
        &entries,
    );
    cycle.extend(std::fs::read(branch_dir.join("data.mdb")).expect("read"));
    let main_leaf = 2 * 4096;
    let ptr = usize::from(u16::from_le_bytes([
        cycle[main_leaf + 16],
        cycle[main_leaf + 17],
    ]));
    let record = main_leaf + ptr + 8 + "threads".len();
    let root = u64::from_le_bytes(cycle[record + 40..record + 48].try_into().expect("8 bytes"));
    let branch = usize::try_from(root).expect("a page") * 4096;
    let first = usize::from(u16::from_le_bytes([cycle[branch + 16], cycle[branch + 17]]));
    let node = branch + first;
    cycle[node..node + 2].copy_from_slice(&((root & 0xffff) as u16).to_le_bytes());
    cycle[node + 2..node + 4].copy_from_slice(&(((root >> 16) & 0xffff) as u16).to_le_bytes());
    let cycle = write("cycle.mdb", &cycle);
    let file = LmdbFile::open(&cycle).expect("open");
    let threads = file.named_database("threads").expect("read").expect("threads");
    let result = file.entries(threads);
    log.append(format!("cycle: {result:?}"));
    assert!(
        matches!(result, Err(LmdbError::Corrupt { .. })),
        "{}",
        log.hint()
    );
}

/// Read every part of the LMDB store at `path` the readers read: the raw
/// walk (named database, entries, each value) and the thread readers over
/// it. Errors are expected for a damaged file; a panic is the failure.
fn read_lmdb_everything(path: &Path) -> String {
    let raw = LmdbFile::open(path).and_then(|file| {
        let Some(threads) = file.named_database("threads")? else {
            return Ok(0usize);
        };
        let mut values = 0usize;
        for entry in file.entries(threads)? {
            values += file.value(&entry).map(|value| value.len()).unwrap_or(0);
        }
        Ok(values)
    });
    let listed = list_threads(path).map(|listed| listed.len());
    let read = read_session(path, None).map(|read| read.records.len());
    let counted = count_lmdb_threads(path);
    format!(
        "raw={} listed={} read={} counted={}",
        raw.map_or_else(|e| e.class().to_string(), |n| n.to_string()),
        listed.map_or_else(|e| e.class().to_string(), |n| n.to_string()),
        read.map_or_else(|e| e.class().to_string(), |n| n.to_string()),
        counted.map_or_else(|e| e.class().to_string(), |n| n.to_string()),
    )
}

/// The LMDB file is untrusted input: every crafted variant of the fixture
/// store (each byte flipped, cut at every length, overflow pages pointed
/// past the end or under-counted, a branch chain deeper than any real tree,
/// page numbers that overflow) must read as an error or as data, never as a
/// panic, and never allocate more than the file holds.
#[test]
#[serial_test::parallel(env)]
fn a_crafted_lmdb_file_never_panics_the_reader() {
    let log = TestLog::new("a_crafted_lmdb_file_never_panics_the_reader");
    let dir = tempfile::tempdir().expect("tempdir");
    let good = fixture::write_lmdb_store(&dir.path().join("threads"));
    let bytes = std::fs::read(&good).expect("read");
    let page = 4096usize;
    let target = dir.path().join("crafted/threads/threads-db.1.mdb/data.mdb");
    std::fs::create_dir_all(target.parent().expect("a parent")).expect("mkdir");
    let mut panics = Vec::new();
    let mut try_bytes = |label: String, crafted: &[u8]| {
        std::fs::write(&target, crafted).expect("write the crafted file");
        match std::panic::catch_unwind(|| read_lmdb_everything(&target)) {
            Ok(outcome) => log.append(format!("{label}: {outcome}")),
            Err(_) => panics.push(label),
        }
    };
    // Every byte flipped, one at a time.
    for offset in 0..bytes.len() {
        let mut crafted = bytes.clone();
        crafted[offset] ^= 0xFF;
        try_bytes(format!("flip@{offset}"), &crafted);
    }
    // Cut at every 61st byte and at every page boundary ± 1.
    let cuts = (0..bytes.len())
        .step_by(61)
        .chain((1..=bytes.len() / page).flat_map(|n| [n * page - 1, n * page + 1]));
    for cut in cuts.filter(|cut| *cut < bytes.len()) {
        try_bytes(format!("cut@{cut}"), &bytes[..cut]);
    }
    // Pages by their header: the overflow page and the leaf whose node
    // points at it (`F_BIGDATA`).
    let pages = bytes.len() / page;
    let flags_of = |n: usize| u16::from_le_bytes([bytes[n * page + 10], bytes[n * page + 11]]);
    let overflow = (2..pages)
        .find(|n| flags_of(*n) & 0x04 != 0)
        .expect("the fixture has an overflow value");
    let (leaf, big_node) = (2..pages)
        .filter(|n| flags_of(*n) & 0x02 != 0)
        .find_map(|n| {
            let base = n * page;
            let lower = usize::from(u16::from_le_bytes([bytes[base + 12], bytes[base + 13]]));
            (0..(lower - 16) / 2).find_map(|index| {
                let at = base + 16 + 2 * index;
                let node = base + usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
                (u16::from_le_bytes([bytes[node + 4], bytes[node + 5]]) & 0x01 != 0)
                    .then_some((n, node))
            })
        })
        .expect("a leaf node with its value in overflow pages");
    let key_size = usize::from(u16::from_le_bytes([
        bytes[big_node + 6],
        bytes[big_node + 7],
    ]));
    let pointer = big_node + 8 + key_size;
    log.append(format!(
        "pages={pages} overflow={overflow} leaf={leaf} node@{big_node}"
    ));
    let with = |edits: &[(usize, &[u8])]| {
        let mut crafted = bytes.clone();
        for (at, value) in edits {
            crafted[*at..*at + value.len()].copy_from_slice(value);
        }
        crafted
    };
    let overflow_count = overflow * page + 12;
    for (label, crafted) in [
        // The overflow chain claims every page there could be: its value's
        // size fits the claim, the read must stop at the end of the file.
        (
            "overflow-count-max",
            with(&[(overflow_count, &u32::MAX.to_le_bytes())]),
        ),
        // The value's size exceeds the pages the chain has.
        (
            "overflow-count-zero",
            with(&[(overflow_count, &0u32.to_le_bytes())]),
        ),
        // The node's overflow page is past the end, at the largest page
        // number (whose offset overflows), or a leaf page.
        (
            "overflow-past-eof",
            with(&[(pointer, &(pages as u64 + 7).to_le_bytes())]),
        ),
        (
            "overflow-page-max",
            with(&[(pointer, &u64::MAX.to_le_bytes())]),
        ),
        (
            "overflow-is-leaf",
            with(&[(pointer, &(leaf as u64).to_le_bytes())]),
        ),
        // The node's data size claims 4 GiB.
        ("node-size-max", with(&[(big_node, &[0xFF; 4])])),
    ] {
        try_bytes(label.to_string(), &crafted);
    }
    // A chain of branch pages, each the only child of the one before,
    // deeper than LMDB's cursor stack: refused, not recursed through.
    let depth = 40usize;
    let mut deep = bytes[..2 * page].to_vec();
    let main_root = 2u64;
    for level in 0..depth {
        let number = 2 + level as u64;
        let mut branch = vec![0u8; page];
        branch[..8].copy_from_slice(&number.to_le_bytes());
        branch[10..12].copy_from_slice(&0x01u16.to_le_bytes());
        branch[12..14].copy_from_slice(&18u16.to_le_bytes());
        branch[16..18].copy_from_slice(&64u16.to_le_bytes());
        let child = number + 1;
        branch[64..66].copy_from_slice(&((child & 0xffff) as u16).to_le_bytes());
        branch[66..68].copy_from_slice(&(((child >> 16) & 0xffff) as u16).to_le_bytes());
        deep.extend_from_slice(&branch);
    }
    // Both metas' main database roots at the first branch page.
    for meta in [0usize, page] {
        let root = meta + 16 + 24 + 48 + 40;
        deep[root..root + 8].copy_from_slice(&main_root.to_le_bytes());
    }
    std::fs::write(&target, &deep).expect("write the deep file");
    let result = LmdbFile::open(&target).and_then(|file| file.named_database("threads"));
    log.append(format!("deep: {result:?}"));
    assert!(
        matches!(&result, Err(LmdbError::Corrupt { detail, .. }) if detail.contains("deeper")),
        "a {depth}-deep chain is refused as too deep: {}",
        log.hint()
    );
    assert!(
        panics.is_empty(),
        "crafted files panicked the reader: {panics:?} {}",
        log.hint()
    );
}

#[test]
#[serial_test::parallel(env)]
fn reading_the_lmdb_store_creates_and_changes_no_file() {
    let log = TestLog::new("reading_the_lmdb_store_creates_and_changes_no_file");
    let dir = tempfile::tempdir().expect("tempdir");
    let threads = dir.path().join("Zed/threads");
    let path = fixture::write_lmdb_store(&threads);
    // With its lock file, and without one: no reader writes or creates it.
    for with_lock in [true, false] {
        if !with_lock {
            std::fs::remove_file(path.with_file_name("lock.mdb")).expect("remove lock.mdb");
        }
        let before = snapshot(dir.path());
        let listed = list_threads(&path).expect("list");
        let read = read_session(&path, Some(LMDB_THREAD_IDS[0])).expect("read");
        let counted = count_lmdb_threads(&path).expect("count");
        let after = snapshot(dir.path());
        log.append(format!(
            "lock={with_lock} files before={} after={} listed={} records={} counted={counted}",
            before.len(),
            after.len(),
            listed.len(),
            read.records.len()
        ));
        assert_eq!(listed.len(), 2, "{}", log.hint());
        assert_eq!(counted, 2, "{}", log.hint());
        assert_eq!(before, after, "lock={with_lock}: {}", log.hint());
    }
}

#[test]
#[serial_test::parallel(env)]
fn the_threads_db_reader_leaves_the_store_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = fixture::write_threads_db(&dir.path().join("Zed/threads"));
    crate::test_support::assert_reads_leave_store_untouched("zed_threads_db", &store, |store| {
        let threads = list_threads(store).expect("list the threads");
        assert_eq!(threads.len(), 3);
        assert_eq!(thread_ids(store).expect("ids").len(), 3);
        let read = read_session(store, Some(THREAD_ID)).expect("read a thread");
        assert_eq!(read.session_id, THREAD_ID);
        assert!(read.records.len() > 5);
    });
}

#[test]
#[serial_test::parallel(env)]
fn threads_db_rows_of_every_schema_and_data_type_are_read() {
    let log = TestLog::new("threads_db_rows_of_every_schema_and_data_type_are_read");
    let dir = tempfile::tempdir().expect("tempdir");
    let current = fixture::write_threads_db(&dir.path().join("a/threads"));
    // A plain-JSON legacy row of the current schema.
    let read = read_session(&current, Some(LEGACY_THREAD_ID)).expect("read the json row");
    log.append(format!("legacy records={}", read.records.len()));
    assert_eq!(read.message_count, 3, "{}", log.hint());
    // The first schema, without the later columns.
    let first = fixture::write_first_schema_threads_db(&dir.path().join("b/threads"));
    let listed = list_threads(&first).expect("list the first schema");
    log.append(format!("first schema: {listed:?}"));
    assert_eq!(
        listed
            .iter()
            .map(|thread| (thread.id.as_str(), thread.message_count))
            .collect::<Vec<_>>(),
        [("v01", 3), ("v00", 2)],
        "{}",
        log.hint()
    );
    // A thread that is not there, and a row that does not decode.
    assert!(
        matches!(
            read_session(&first, Some("nope")),
            Err(ZedError::ThreadMissing { .. })
        ),
        "{}",
        log.hint()
    );
    let connection = rusqlite::Connection::open(&first).expect("open");
    connection
        .execute(
            "INSERT INTO threads VALUES ('bad', 'Synthetic', '2024-01-01T00:00:00Z', 'zstd', x'00010203')",
            [],
        )
        .expect("insert");
    connection
        .execute(
            "INSERT INTO threads VALUES ('odd', 'Synthetic', '2024-01-01T00:00:00Z', 'brotli', x'7b7d')",
            [],
        )
        .expect("insert");
    drop(connection);
    let bad = read_session(&first, Some("bad")).expect_err("a damaged row");
    let odd = read_session(&first, Some("odd")).expect_err("an unknown data type");
    log.append(format!("bad={bad} odd={odd}"));
    assert_eq!(bad.class(), "zstd", "{}", log.hint());
    assert_eq!(odd.class(), "unknown-data-type", "{}", log.hint());
    // Listed with one message each, so that their readers say why.
    let listed = list_threads(&first).expect("list");
    assert!(
        listed.iter().any(|thread| thread.id == "bad" && thread.message_count == 1),
        "{}",
        log.hint()
    );
}

#[test]
#[serial_test::parallel(env)]
fn store_dirs_cover_every_platforms_data_config_and_state_directories() {
    let home = Path::new("/h");
    let env = |_: &str| None;
    let dirs = store_dirs(home, &env);
    for expected in [
        "/h/Library/Application Support/Zed/threads",
        "/h/.local/share/zed/threads",
        "/h/AppData/Local/Zed/threads",
        "/h/.config/zed/conversations",
        "/h/.local/state/Zed/conversations",
        "/h/.local/state/zed/conversations",
    ] {
        assert!(
            dirs.contains(&PathBuf::from(expected)),
            "{expected} in {dirs:?}"
        );
    }
}

#[test]
#[serial_test::parallel(env)]
fn an_lmdb_store_without_threads_lists_none() {
    let log = TestLog::new("an_lmdb_store_without_threads_lists_none");
    let dir = tempfile::tempdir().expect("tempdir");
    // The environment `ThreadsDatabase::new` leaves before it stores a
    // thread: its `threads` database created and empty (16 KiB pages, as on
    // Apple silicon); and one without even that.
    let empty = dir.path().join("a/threads/threads-db.1.mdb/data.mdb");
    fixture::write_lmdb(&empty, 16384, Some("threads"), &[]);
    let bare = dir.path().join("b/threads/threads-db.1.mdb/data.mdb");
    fixture::write_lmdb(&bare, 4096, None, &[]);
    for path in [&empty, &bare] {
        let listed = list_threads(path);
        log.append(format!(
            "{} bytes: {listed:?}",
            std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
        ));
        assert_eq!(listed.expect("list").len(), 0, "{}", log.hint());
        assert_eq!(
            count_lmdb_threads(path).expect("count"),
            0,
            "{}",
            log.hint()
        );
        assert!(
            matches!(read_session(path, None), Err(ZedError::NoThread(_))),
            "{}",
            log.hint()
        );
    }
    assert_eq!(
        std::fs::metadata(&empty).expect("stat").len(),
        3 * 16384,
        "{}",
        log.hint()
    );
}

/// A thread that decompresses past a record's length is refused as too
/// large before it is parsed (SEC-681), however small its zstd: 40 MiB of
/// one JSON string compress to a few kilobytes.
#[test]
#[serial_test::parallel(env)]
fn a_thread_decompressing_past_a_record_is_too_large() {
    let document = format!("\"{}\"", "a".repeat(40 << 20));
    let compressed = zstd::encode_all(document.as_bytes(), 3).expect("compress");
    assert!(
        compressed.len() < 1 << 20,
        "{} bytes compressed",
        compressed.len()
    );
    match decode_thread("t1", "zstd", &compressed) {
        Err(ZedError::TooLarge { .. }) => {}
        Ok(_) => panic!("the thread was decompressed and parsed whole"),
        Err(other) => panic!("refused, but not as too large: {other}"),
    }
}

/// A FIFO given as a Zed store cannot block the probe of its kind
/// (SEC-681): it is opened without blocking and refused.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn a_fifo_given_as_a_store_does_not_block_its_probe() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("threads");
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
    // SAFETY: `c_path` is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(ZedStoreFile::of_file(&path));
    });
    let kind = receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the probe blocked on a FIFO");
    assert_eq!(kind, None);
}
