// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the adapter tests: a real history store (the
//! row-encrypted store on a real SQLite file in a temporary directory, with
//! an invented key) and readers of what an adapter wrote.

#![allow(dead_code)]

use ah_domain_types::conversation::{ConversationTranscript, HISTORY_MODEL_SOURCES};
use ah_local_db::history::{EncryptedHistoryStore, HistoryFilter, HistoryStore as _};
use ah_local_db::{Database, EncryptedChatHistoryStore, PoolConfig, SymmetricKey};

/// A history store on a temporary SQLite file.
pub struct StoreFixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl StoreFixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        Self { _dir: dir, path }
    }

    /// Open (or reopen) the store, as a restarted daemon would.
    pub async fn open(&self) -> EncryptedHistoryStore {
        let db = Database::open_sqlite_path(&self.path, &PoolConfig::default())
            .await
            .expect("open the fixture database");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([0x3C; 32]),
        )
        .await
        .expect("open the history store");
        EncryptedHistoryStore::new(store)
    }
}

/// A filter of every source.
pub fn every_source() -> HistoryFilter {
    HistoryFilter::of_sources(HISTORY_MODEL_SOURCES)
}

/// A filter of one partition of every source.
pub fn partition(partition: &str) -> HistoryFilter {
    HistoryFilter {
        partition: Some(partition.to_string()),
        ..every_source()
    }
}

/// Every transcript `filter` admits, by platform conversation id.
pub async fn transcripts(
    store: &EncryptedHistoryStore,
    filter: &HistoryFilter,
) -> Vec<ConversationTranscript> {
    let conversations = store.conversations(filter, 1_000).await.expect("list");
    let mut out = Vec::new();
    for conversation in conversations {
        out.push(
            store
                .transcript(&conversation.id, filter)
                .await
                .expect("read")
                .expect("listed, so readable"),
        );
    }
    out.sort_by(|a, b| {
        a.conversation
            .platform_conversation_id
            .cmp(&b.conversation.platform_conversation_id)
    });
    out
}

/// What a synchronous piece of work cost the thread that ran it: memory
/// through [`meter::Meter`] (when the test binary installs it as its global
/// allocator) and, on Linux, the bytes it read from files.
///
/// Both are per thread, so the tests running beside it on other threads do
/// not blur them.
pub mod meter {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    /// The system allocator, counting what each thread holds allocated and
    /// the most it has held since [`reset_peak`].
    pub struct Meter;

    thread_local! {
        static LIVE: Cell<isize> = const { Cell::new(0) };
        static PEAK: Cell<isize> = const { Cell::new(0) };
    }

    fn note(delta: isize) {
        // `try_with`: a thread's last frees can come after its locals are
        // gone. The cells are `const` and have no destructor, so counting
        // never allocates.
        let _ = LIVE.try_with(|live| {
            let now = live.get().wrapping_add(delta);
            live.set(now);
            let _ = PEAK.try_with(|peak| {
                if now > peak.get() {
                    peak.set(now);
                }
            });
        });
    }

    fn size(bytes: usize) -> isize {
        isize::try_from(bytes).unwrap_or(isize::MAX)
    }

    // SAFETY: every method forwards to the system allocator with the
    // caller's arguments unchanged and returns its result; the meter only
    // counts the sizes.
    unsafe impl GlobalAlloc for Meter {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
            let pointer = unsafe { System.alloc(layout) };
            if !pointer.is_null() {
                note(size(layout.size()));
            }
            pointer
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s
            // contract.
            let pointer = unsafe { System.alloc_zeroed(layout) };
            if !pointer.is_null() {
                note(size(layout.size()));
            }
            pointer
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
            unsafe { System.dealloc(pointer, layout) };
            note(-size(layout.size()));
        }

        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
            let moved = unsafe { System.realloc(pointer, layout, new_size) };
            if !moved.is_null() {
                note(size(new_size) - size(layout.size()));
            }
            moved
        }
    }

    /// Start a new peak at what this thread holds now, and return that.
    pub fn reset_peak() -> isize {
        let now = LIVE.with(Cell::get);
        PEAK.with(|peak| peak.set(now));
        now
    }

    /// The most this thread has held since [`reset_peak`] returned `start`,
    /// above `start`.
    pub fn peak_since(start: isize) -> isize {
        PEAK.with(Cell::get) - start
    }

    /// The bytes this thread has read so far (see [`read_bytes`]).
    #[cfg(target_os = "linux")]
    pub fn thread_read_bytes() -> u64 {
        read_bytes(std::path::Path::new("/proc/thread-self/io"))
    }

    /// The `io` file of this thread under `/proc`, by a name other threads
    /// can read too (`/proc/thread-self` names the reading thread).
    #[cfg(target_os = "linux")]
    pub fn thread_io() -> std::path::PathBuf {
        let task = std::fs::read_link("/proc/thread-self").expect("read /proc/thread-self");
        std::path::Path::new("/proc").join(task).join("io")
    }

    /// The bytes the thread of the `io` file at `io` has read so far: its
    /// `rchar`, which counts what `read(2)` and its kin returned to it
    /// (<https://www.kernel.org/doc/html/latest/filesystems/proc.html>).
    #[cfg(target_os = "linux")]
    pub fn read_bytes(io: &std::path::Path) -> u64 {
        let text = std::fs::read_to_string(io)
            .unwrap_or_else(|error| panic!("read {} (task I/O accounting): {error}", io.display()));
        text.lines()
            .find_map(|line| line.strip_prefix("rchar:"))
            .and_then(|count| count.trim().parse().ok())
            .unwrap_or_else(|| panic!("an rchar line in {}", io.display()))
    }

    /// What `work` cost this thread: its result, the bytes it read from
    /// files (Linux only, `None` elsewhere) and the most memory it held at
    /// once.
    pub fn measure<T>(work: impl FnOnce() -> T) -> (T, Option<u64>, isize) {
        #[cfg(target_os = "linux")]
        let read_before = thread_read_bytes();
        let held_before = reset_peak();
        let out = work();
        let held = peak_since(held_before);
        #[cfg(target_os = "linux")]
        let read = Some(thread_read_bytes() - read_before);
        #[cfg(not(target_os = "linux"))]
        let read = None;
        (out, read, held)
    }
}

/// A file of `length` bytes holding `prefix` and then a hole: a sparse file,
/// so hundreds of MiB cost no disk and no time to write.
pub fn sparse(path: &std::path::Path, prefix: &[u8], length: u64) {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    let mut file = std::fs::File::create(path).expect("create");
    file.write_all(prefix).expect("write the prefix");
    file.set_len(length).expect("extend");
}

/// The transcript whose platform conversation id is `id`.
pub fn find<'a>(transcripts: &'a [ConversationTranscript], id: &str) -> &'a ConversationTranscript {
    transcripts
        .iter()
        .find(|t| t.conversation.platform_conversation_id.as_deref() == Some(id))
        .unwrap_or_else(|| {
            panic!(
                "no conversation {id}; have {:?}",
                transcripts
                    .iter()
                    .map(|t| t.conversation.platform_conversation_id.clone())
                    .collect::<Vec<_>>()
            )
        })
}
