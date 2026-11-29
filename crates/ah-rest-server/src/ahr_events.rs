// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AHR event recording and reconstruction for session events.
//!
//! This module bridges the REST server's `SessionEvent` type with the AHR
//! binary recording format. It provides:
//!
//! - **Writing**: Converting `SessionEvent` to `RecAgentEvent` records and
//!   appending them to a per-session `events.ahr` file.
//! - **Reading**: Reconstructing a `Vec<SessionEvent>` from a historic
//!   `events.ahr` file for replay in the SSE handler.
//!
//! Each session gets its own `events.ahr` file at:
//! `{recordings_dir}/{session_id}/events.ahr`
//!
//! This file is separate from `recording.ahr` (PTY output managed by the
//! recorder process) to avoid cross-process coordination.

use crate::recording_summaries::RecordingSummaryMaintainer;
use ah_config_types::session_trust::SessionTrustClass;
use ah_core::EventStoragePolicy;
use ah_recorder::format::{
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_SESSION_INFO, RecAgentEvent, Record, session_event_kind_tag,
};
use ah_recorder::reader::AhrReader;
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_rest_api_contract::SessionEvent;
use ah_third_party_sinks::ahr_event_stream::event_stream_payload;
use anyhow::{Context, Result};
use fs2::FileExt;
use std::cell::Cell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tracing::{debug, trace, warn};

const DELIVERY_OPERATION_ID_FIELD: &str = "_ah_delivery_operation_id";
const DELIVERY_EVENT_INDEX_FIELD: &str = "_ah_delivery_event_index";

/// The most `events.ahr` writers one registry keeps open at once
/// (Auto-Daemonization.md § "Event writer lifetime").
///
/// Each cached writer holds one descriptor. Sessions release theirs when they
/// end ([`AhrEventWriterRegistry::finalize_session`]); the cap bounds the
/// sessions that never do (abandoned, or whose terminal status was lost), so
/// a long-running daemon or hub cannot run into `RLIMIT_NOFILE`. A writer is
/// reopened in append mode on its session's next write, so the cap only costs
/// a reopen for a session idle long enough to be evicted.
pub const MAX_CACHED_WRITERS: usize = 64;

/// The most writers a hub keeps open: a quarter of its open-file soft limit,
/// between [`MAX_CACHED_WRITERS`] and this. A hub serves about a hundred
/// active sessions at once (HHP-M5, audit row I5), and a cap below that makes
/// it close and reopen writers in turn on every append.
pub const MAX_HUB_CACHED_WRITERS: usize = 1024;

/// The writer cap for a process whose open-file soft limit is `nofile_soft`
/// (`getrlimit(RLIMIT_NOFILE)`): a quarter of it, leaving the rest for SQLite
/// connections and sockets, clamped to
/// [`MAX_CACHED_WRITERS`]..=[`MAX_HUB_CACHED_WRITERS`].
pub fn writer_cap_for_nofile(nofile_soft: u64) -> usize {
    usize::try_from(nofile_soft / 4)
        .unwrap_or(usize::MAX)
        .clamp(MAX_CACHED_WRITERS, MAX_HUB_CACHED_WRITERS)
}

/// [`writer_cap_for_nofile`] for this process' current soft limit, or
/// [`MAX_CACHED_WRITERS`] when it cannot be read.
pub fn writer_cap_for_this_process() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes the limit into the valid, aligned
        // `rlimit` it is given and reads nothing else.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
            // `rlim_t` is `u64` on every Unix this builds for.
            return writer_cap_for_nofile(limit.rlim_cur);
        }
    }
    MAX_CACHED_WRITERS
}

/// Manages per-session AHR event writers.
///
/// Thread-safe: uses interior mutability so it can be shared across
/// async tasks without holding the session store's write lock.
pub struct AhrEventWriterRegistry {
    writers: Mutex<WriterCache>,
    /// The most writers kept open ([`Self::with_max_cached_writers`]).
    max_cached_writers: usize,
    recordings_dir: PathBuf,
    policy: EventStoragePolicy,
    /// The recording summary maintainer, told the session whenever its
    /// events lock is released ([`Self::set_recording_summaries`]).
    recording_summaries: OnceLock<Arc<RecordingSummaryMaintainer>>,
    /// Where [`Self::append_event`] last left each session's `events.ahr`.
    next_indexes: Mutex<HashMap<String, IndexCursor>>,
    #[cfg(feature = "test-support")]
    hooks: Mutex<test_hooks::Hooks>,
}

/// The next free AHR event index of a session's `events.ahr`, as of the
/// file's length when it was last read or written by
/// [`AhrEventWriterRegistry::append_event`].
///
/// A cache only: the file is the authority. Other writers append to the same
/// file (the REST store's delivery records, through a separate registry, or
/// another process sharing the recordings directory), always whole blocks
/// under the session's events lock. So while the file is still the one the
/// cursor was taken on and has not shrunk, `scanned_len` is a block boundary
/// and only the bytes after it can hold indexes the cursor has not seen.
struct IndexCursor {
    file: FileIdentity,
    scanned_len: u64,
    next: u32,
}

/// A session's held events lock (`events.ahr.lock`), released when dropped.
///
/// Every write, flush, truncation and finalize of a session's `events.ahr`
/// happens under it, so its release is when the recording may have changed:
/// the registry's recording summary maintainer is told then, after the write
/// was flushed. Releasing a lock taken only to read tells it too, which
/// costs the maintainer a `stat` of an unchanged recording.
struct EventsLock {
    _file: File,
    changed: Option<(Arc<RecordingSummaryMaintainer>, String)>,
}

impl Drop for EventsLock {
    fn drop(&mut self) {
        if let Some((maintainer, session_id)) = self.changed.take() {
            maintainer.notify(&session_id);
        }
    }
}

/// A session's cached writer and the identity of the file it writes to.
///
/// The identity is how a cached writer notices that its `events.ahr` was
/// removed or replaced by someone else (a re-import's truncation in another
/// process sharing the recordings directory,
/// Fleet-Session-Archive.md §3 "Native-file check"): the writer holds the old
/// inode open, so without the check it would keep appending to a file no
/// reader will ever open again.
struct CachedWriter {
    writer: Arc<Mutex<AhrWriter>>,
    file: FileIdentity,
    /// [`WriterCache::clock`] at this writer's last use: the eviction order.
    last_used: u64,
}

/// The open writers, bounded by the registry's cap
/// ([`AhrEventWriterRegistry::max_cached_writers`]) in least-recently-used
/// order.
#[derive(Default)]
struct WriterCache {
    map: HashMap<String, CachedWriter>,
    /// Ticks once per use of any writer. A logical clock rather than
    /// `Instant`, so the order is total and never ties.
    clock: u64,
}

impl WriterCache {
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }
}

/// The identity of the file at a path, compared on every write through a
/// cached writer ([`AhrEventWriterRegistry::get_or_create_writer`]), live
/// sessions included, so it is kept cheap.
///
/// It holds no descriptor or handle: the cached writer keeps its own file
/// open, so that file's identity cannot be reused for another file while the
/// identity is compared against it, and a retained handle would only cost a
/// second one per cached session.
///
/// * Unix: the device and inode from one `stat(2)`
///   (<https://man7.org/linux/man-pages/man2/stat.2.html>).
/// * Windows: the volume serial number and the 128-bit file id
///   (`FILE_ID_INFO`), read through a handle that is opened and closed again
///   (`GetFileInformationByHandleEx` with `FileIdInfo`,
///   <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getfileinformationbyhandleex>,
///   <https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info>).
///   The 64-bit file index of `GetFileInformationByHandle` is not unique on
///   ReFS; the 128-bit id is. `std` opens the handle with its default share
///   mode (read, write and delete), so taking the identity never stops a
///   re-import from removing the file.
#[derive(Clone, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev_ino: (u64, u64),
    #[cfg(windows)]
    volume_file_id: (u64, [u8; 16]),
}

impl FileIdentity {
    /// The identity of the file `path` names now (symlinks followed).
    fn of(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(path)?;
            Ok(Self {
                dev_ino: (metadata.dev(), metadata.ino()),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
            };

            let file = std::fs::File::open(path)?;
            let mut information = FILE_ID_INFO::default();
            // SAFETY: the handle is owned by `file`, which stays open for the
            // call, and `information` is a writable, aligned `FILE_ID_INFO`
            // whose size is the buffer size passed, as `FileIdInfo` requires.
            let queried = unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                    FileIdInfo,
                    std::ptr::addr_of_mut!(information).cast(),
                    std::mem::size_of::<FILE_ID_INFO>() as u32,
                )
            };
            if queried == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self {
                volume_file_id: (
                    information.VolumeSerialNumber,
                    information.FileId.Identifier,
                ),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no file identity on this platform",
            ))
        }
    }

    /// The identity as text, for a reader that stores where it stopped
    /// ([`TailPosition::file_identity`]): `dev:ino` on Unix, the volume
    /// serial and the file id in hex on Windows.
    fn key(&self) -> String {
        #[cfg(unix)]
        {
            format!("{}:{}", self.dev_ino.0, self.dev_ino.1)
        }
        #[cfg(windows)]
        {
            let id: String =
                self.volume_file_id.1.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{:x}:{id}", self.volume_file_id.0)
        }
        #[cfg(not(any(unix, windows)))]
        {
            String::new()
        }
    }

    /// The identity [`Self::key`] wrote, `None` for text it did not.
    fn from_key(key: &str) -> Option<Self> {
        let (first, second) = key.split_once(':')?;
        #[cfg(unix)]
        {
            Some(Self {
                dev_ino: (first.parse().ok()?, second.parse().ok()?),
            })
        }
        #[cfg(windows)]
        {
            let volume = u64::from_str_radix(first, 16).ok()?;
            if second.len() != 32 {
                return None;
            }
            let mut id = [0_u8; 16];
            for (index, byte) in id.iter_mut().enumerate() {
                *byte = u8::from_str_radix(second.get(index * 2..index * 2 + 2)?, 16).ok()?;
            }
            Some(Self {
                volume_file_id: (volume, id),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (first, second);
            None
        }
    }
}

/// The identity of the file `path` names now, as [`TailPosition::file_identity`]
/// holds it: what the recording summary backfill compares a stored position
/// with, without opening the file.
pub fn file_identity_key(path: &Path) -> std::io::Result<String> {
    FileIdentity::of(path).map(|identity| identity.key())
}

impl AhrEventWriterRegistry {
    /// Create a new registry.
    ///
    /// Writers are lazily created on first use for each session.
    pub fn new(recordings_dir: PathBuf, policy: EventStoragePolicy) -> Self {
        Self {
            writers: Mutex::new(WriterCache::default()),
            max_cached_writers: MAX_CACHED_WRITERS,
            recordings_dir,
            policy,
            recording_summaries: OnceLock::new(),
            next_indexes: Mutex::new(HashMap::new()),
            #[cfg(feature = "test-support")]
            hooks: Mutex::new(test_hooks::Hooks::default()),
        }
    }

    /// Keep at most `cap` writers open (at least one) instead of
    /// [`MAX_CACHED_WRITERS`]: the hub's is [`writer_cap_for_this_process`].
    pub fn with_max_cached_writers(mut self, cap: usize) -> Self {
        self.max_cached_writers = cap.max(1);
        self
    }

    /// The most writers this registry keeps open.
    pub fn max_cached_writers(&self) -> usize {
        self.max_cached_writers
    }

    /// Install the recording summary maintainer, told of every change to a
    /// session's recording ([`crate::recording_summaries`]). Only the first
    /// installation takes; returns whether this one did.
    pub fn set_recording_summaries(&self, maintainer: Arc<RecordingSummaryMaintainer>) -> bool {
        self.recording_summaries.set(maintainer).is_ok()
    }

    /// The recording summary maintainer, when one was installed.
    pub fn recording_summaries(&self) -> Option<&Arc<RecordingSummaryMaintainer>> {
        self.recording_summaries.get()
    }

    /// Return the event-storage policy this registry was configured with.
    pub fn policy(&self) -> EventStoragePolicy {
        self.policy
    }

    /// Return the root directory containing per-session `events.ahr` files.
    pub fn recordings_dir(&self) -> &Path {
        &self.recordings_dir
    }

    /// Get or create the AHR writer for a session's events file.
    ///
    /// Every caller holds the session's events lock
    /// ([`Self::lock_session_events`]). A cached writer is reused only while
    /// `events.ahr` is still the file it opened: when the file was removed or
    /// replaced (another process truncated the recording for a re-import), the
    /// cached writer is dropped and a fresh one opens the current file, so no
    /// record is appended to an unlinked inode.
    ///
    /// Opening a writer recovers the recording's block tail, which reads the
    /// whole recording (`AhrWriter::open_append`): minutes for one of hundreds
    /// of MB. It runs without the registry mutex, under the session's events
    /// lock alone, so a reopen holds up only its own session's writes
    /// (Auto-Daemonization.md § "Event writer lifetime", "Reopened on
    /// demand"). The mutex is taken to look the writer up and again to cache
    /// the one opened; the events lock keeps any other writer of the session
    /// from opening it meanwhile.
    fn get_or_create_writer(&self, session_id: &str) -> Result<Arc<Mutex<AhrWriter>>> {
        // Defense-in-depth: refuse session_ids that would let an attacker
        // escape `recordings_dir` and create/append files outside the
        // recordings root. The wire-protocol `RegisterSession` handler and
        // REST handlers each enforce this at their boundary, but the
        // writer-side check ensures any future caller that forgets is
        // still safe.
        if !is_safe_session_id_component(session_id) {
            anyhow::bail!(
                "refusing to open AHR events writer for unsafe session_id (would escape recordings_dir)"
            );
        }

        let events_path = self.recordings_dir.join(session_id).join("events.ahr");
        // A writer taken out of the cache is closed (flushed and synced)
        // after the registry mutex is released: no other session's append
        // waits for this file's I/O (HHP-M5, audit row I5).
        let stale = {
            let mut writers = self.lock_writers()?;
            let now = writers.tick();
            if let Some(cached) = writers.map.get_mut(session_id) {
                // Any failure to identify the current file (it is gone, or
                // cannot be opened) counts as a replacement: the reopen below
                // then either succeeds on the current file or reports why it
                // cannot.
                let current = FileIdentity::of(&events_path).ok();
                if current.as_ref() == Some(&cached.file) {
                    cached.last_used = now;
                    return Ok(Arc::clone(&cached.writer));
                }
                debug!(
                    session_id = %session_id,
                    path = %events_path.display(),
                    "AHR events file was removed or replaced; reopening its writer"
                );
                // Dropping the stale writer flushes its buffered records into
                // the file it opened, never into the current one.
                writers.map.remove(session_id)
            } else {
                None
            }
        };
        if let Some(stale) = stale {
            self.close_cached_writer(session_id, stale);
        }

        debug!(
            session_id = %session_id,
            path = %events_path.display(),
            "Opening AHR events writer (append mode)"
        );

        // Open in append mode so the M9 daemon-side aggregator can adopt
        // an existing `events.ahr` (left behind by a prior daemon
        // process) without truncating the partial recording. Blocks are
        // independent in the AHR format, so appending is safe.
        #[cfg(feature = "test-support")]
        self.pause_before_open(session_id);
        // The tail hint makes the next reopen of this recording decode its
        // last block instead of all of it (HHP-M5, audit row I6).
        let config = WriterConfig::default().with_tail_hint(true);
        let writer = AhrWriter::open_append(&events_path, config).with_context(|| {
            format!(
                "Failed to open events AHR writer at {}",
                events_path.display()
            )
        })?;
        // The events lock is held, so the file just opened is still the one
        // at the path.
        let file = FileIdentity::of(&events_path).with_context(|| {
            format!(
                "Failed to identify events AHR file at {}",
                events_path.display()
            )
        })?;
        let writer = Arc::new(Mutex::new(writer));

        let (evicted, previous) = {
            let mut writers = self.lock_writers()?;
            let now = writers.tick();
            // Make room before caching, so the cache never holds more than the
            // cap (Auto-Daemonization.md § "Event writer lifetime").
            let evicted = self.evict_least_recently_used(&mut writers);
            let previous = writers.map.insert(
                session_id.to_string(),
                CachedWriter {
                    writer: Arc::clone(&writer),
                    file,
                    last_used: now,
                },
            );
            (evicted, previous)
        };
        // Closed after the registry mutex is released, each under its own
        // session's events lock (held by the eviction until it is closed).
        for eviction in evicted {
            eviction.close(self);
        }
        if let Some(previous) = previous {
            // Only a caller that did not hold the events lock could have
            // cached one meanwhile; flush it rather than lose its records.
            self.close_cached_writer(session_id, previous);
        }
        Ok(writer)
    }

    /// The writer cache, or an error if a panic poisoned its mutex.
    fn lock_writers(&self) -> Result<std::sync::MutexGuard<'_, WriterCache>> {
        self.writers
            .lock()
            .map_err(|e| anyhow::anyhow!("AHR writer registry lock poisoned: {}", e))
    }

    /// Serialize AHR block writes and idempotence scans across registry and
    /// process boundaries. Multiple REST workers may share a recordings
    /// directory, while the writer registry mutex protects only one process.
    ///
    /// Blocking. The lock is an advisory lock on a separate open of
    /// `events.ahr.lock`, so a holder that locks again deadlocks itself: code
    /// that holds a [`SessionEventsGuard`] writes through it.
    fn lock_session_events(&self, session_id: &str) -> Result<EventsLock> {
        anyhow::ensure!(
            is_safe_session_id_component(session_id),
            "refusing to lock AHR events for unsafe session_id"
        );
        let session_dir = self.recordings_dir.join(session_id);
        std::fs::create_dir_all(&session_dir).with_context(|| {
            format!(
                "creating AHR session directory at {}",
                session_dir.display()
            )
        })?;
        let lock_path = session_dir.join("events.ahr.lock");
        let lock = OpenOptions::new()
            .create(true)
            // The inode carries only the advisory lock. Preserve it across
            // open calls instead of implying that opening may truncate it.
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("opening AHR event lock at {}", lock_path.display()))?;
        if FileExt::try_lock_exclusive(&lock).is_err() {
            #[cfg(feature = "test-support")]
            self.observe_lock_wait(session_id);
            FileExt::lock_exclusive(&lock)
                .with_context(|| format!("locking AHR events at {}", lock_path.display()))?;
        }
        Ok(EventsLock {
            _file: lock,
            changed: self
                .recording_summaries
                .get()
                .map(|maintainer| (Arc::clone(maintainer), session_id.to_string())),
        })
    }

    /// Take a session's events lock for a sequence of steps that must not
    /// interleave with a truncation of its recording, and return the guard
    /// the steps write through.
    ///
    /// The recording routes of an imported session hold it from the
    /// recording-generation check to the high-water-mark update, and a
    /// re-import holds it across the transaction that truncates the recording
    /// and moves it to a new generation (Fleet-Session-Archive.md §3,
    /// "Native-file check"). It is the file lock every writer of the session
    /// takes, so the serialization also holds across processes that share the
    /// recordings directory. The blocking acquisition runs on the blocking
    /// pool, so a waiter never stalls an async worker.
    pub async fn lock_session(self: &Arc<Self>, session_id: &str) -> Result<SessionEventsGuard> {
        let registry = Arc::clone(self);
        let owned_id = session_id.to_string();
        let file = tokio::task::spawn_blocking(move || registry.lock_session_events(&owned_id))
            .await
            .context("joining the AHR events lock acquisition")??;
        let guard = SessionEventsGuard {
            registry: Arc::clone(self),
            session_id: session_id.to_string(),
            _file_lock: file,
        };
        #[cfg(feature = "test-support")]
        self.pause_after_lock(session_id).await;
        Ok(guard)
    }

    /// Append a session event at the next free index of the session's
    /// `events.ahr`, and return that index; `None` when the policy writes no
    /// AHR.
    ///
    /// The index is allocated under the session's events lock from the file
    /// itself: one more than the highest index any writer has put in it. That
    /// is the rule [`Self::write_delivery_event_once`] follows for a file it
    /// shares, so the recording aggregator and the delivery projection never
    /// give one index to two events, and a daemon that adopts an existing
    /// recording after a restart continues after its last index. Each
    /// session's indexes are its own and contiguous. The file is read only
    /// from where this registry last left it ([`IndexCursor`]), so a live
    /// session costs a `stat`, not a rescan, per event. The flush is part of
    /// success: the next allocation reads the file.
    pub fn append_event(&self, session_id: &str, event: &SessionEvent) -> Result<Option<u32>> {
        Ok(self
            .append_events(session_id, std::slice::from_ref(event))?
            .map(|indexes| indexes.start))
    }

    /// [`Self::append_event`] for a batch: the events get consecutive
    /// indexes, returned as a range, and are written as one AHR block under
    /// one acquisition of the session's events lock, with one index
    /// allocation and one flush for the batch (HHP-M5, audit rows I7 and I9:
    /// the topic persists its published events in batches). `None` when the
    /// policy writes no AHR; an empty batch writes nothing. Blocking: call it
    /// on the blocking pool. On an error nothing of the batch is reported
    /// written; a block that reached the file is complete, and the next
    /// allocation reads past it.
    pub fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEvent],
    ) -> Result<Option<std::ops::Range<u32>>> {
        if !self.policy.writes_to_ahr() {
            return Ok(None);
        }
        if events.is_empty() {
            return Ok(Some(0..0));
        }

        let _file_lock = self.lock_session_events(session_id)?;
        let writer = self.get_or_create_writer(session_id)?;
        let mut writer_guard = writer.lock().map_err(|error| {
            anyhow::anyhow!("AHR writer lock poisoned for session {session_id}: {error}")
        })?;
        // A record this writer still buffers holds an index the file does not
        // show yet.
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing AHR before allocating an index for {session_id}"))?;
        let first = self.next_event_index_locked(session_id)?;
        let next = u32::try_from(events.len())
            .ok()
            .and_then(|count| first.checked_add(count))
            .ok_or_else(|| anyhow::anyhow!("AHR event index space exhausted for {session_id}"))?;
        for (event_idx, event) in (first..next).zip(events) {
            writer_guard
                .append_record(session_event_to_record(event, event_idx, session_id))
                .with_context(|| {
                    format!("appending event {event_idx} to AHR for session {session_id}")
                })?;
        }
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing events {first}..{next} for session {session_id}"))?;
        drop(writer_guard);

        // The lock is still held, so the file ends with this batch.
        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let cursor = std::fs::metadata(&events_path).and_then(|metadata| {
            Ok(IndexCursor {
                file: FileIdentity::of(&events_path)?,
                scanned_len: metadata.len(),
                next,
            })
        });
        let mut cursors = self
            .next_indexes
            .lock()
            .map_err(|error| anyhow::anyhow!("AHR index cursors lock poisoned: {error}"))?;
        match cursor {
            Ok(cursor) => {
                cursors.insert(session_id.to_string(), cursor);
            }
            // The next allocation reads the whole file instead.
            Err(_) => {
                cursors.remove(session_id);
            }
        }

        trace!(session_id = %session_id, first, next, "Appended events to AHR");
        Ok(Some(first..next))
    }

    /// The next free index of a session's `events.ahr` (0 for an empty or
    /// missing file). The caller holds the session's events lock and has
    /// flushed this registry's writer, so the file ends at a block boundary.
    fn next_event_index_locked(&self, session_id: &str) -> Result<u32> {
        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let length = match std::fs::metadata(&events_path) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => {
                return Err(anyhow::Error::new(error)
                    .context(format!("reading the size of {}", events_path.display())));
            }
        };
        let identity = FileIdentity::of(&events_path)
            .with_context(|| format!("identifying {}", events_path.display()))?;
        // Copied out, so the cursors' mutex is not held across the read.
        let known = self
            .next_indexes
            .lock()
            .map_err(|error| anyhow::anyhow!("AHR index cursors lock poisoned: {error}"))?
            .get(session_id)
            .filter(|cursor| cursor.file == identity && cursor.scanned_len <= length)
            .map(|cursor| (cursor.scanned_len, cursor.next));
        let next = match known {
            Some((scanned_len, next)) if scanned_len == length => next,
            Some((scanned_len, next)) => {
                match next_event_index_after(&events_path, scanned_len, next) {
                    Ok(next) => next,
                    // A tail that does not start where the cursor stopped: the
                    // file was rewritten in place, so read it all.
                    Err(error) => {
                        debug!(
                            session_id = %session_id,
                            error = %error,
                            "AHR index cursor does not fit the file; reading it from the start"
                        );
                        next_event_index_after(&events_path, 0, 0)?
                    }
                }
            }
            None => next_event_index_after(&events_path, 0, 0)?,
        };
        self.next_indexes
            .lock()
            .map_err(|error| anyhow::anyhow!("AHR index cursors lock poisoned: {error}"))?
            .insert(
                session_id.to_string(),
                IndexCursor {
                    file: identity,
                    scanned_len: length,
                    next,
                },
            );
        Ok(next)
    }

    /// Forget where [`Self::append_event`] left a session's file.
    fn forget_index_cursor(&self, session_id: &str) {
        if let Ok(mut cursors) = self.next_indexes.lock() {
            cursors.remove(session_id);
        }
    }

    /// Write a session event to the AHR file at `event_idx` if the policy
    /// says to.
    ///
    /// The caller chooses the index. A writer whose file other writers share
    /// takes one from the file with [`Self::append_event`] instead.
    ///
    /// Returns Ok(()) even if writing is skipped (policy disabled, etc.)
    /// so callers don't need to handle the "not writing" case.
    pub fn write_event(
        &self,
        session_id: &str,
        event: &SessionEvent,
        event_idx: u32,
    ) -> Result<()> {
        if !self.policy.writes_to_ahr() {
            return Ok(());
        }

        // A write that cannot be made is reported, not skipped quietly: the
        // caller's event is then in SQL only, and the session's persisted
        // wait state, advanced from this file, must be rebuilt from the
        // merged history (review of milestone M16, finding 2).
        let _file_lock = self
            .lock_session_events(session_id)
            .with_context(|| format!("Failed to lock the AHR events of session {session_id}"))?;
        let writer = self.get_or_create_writer(session_id).with_context(|| {
            format!("Failed to open the AHR events writer of session {session_id}")
        })?;

        let record = session_event_to_record(event, event_idx, session_id);

        let mut writer_guard = writer.lock().map_err(|e| {
            anyhow::anyhow!("AHR writer lock poisoned for session {}: {}", session_id, e)
        })?;

        writer_guard.append_record(record).with_context(|| {
            format!(
                "Failed to append event {} to AHR for session {}",
                event_idx, session_id
            )
        })?;

        // Flush immediately after each event write. Event AHR files have very few
        // records (tens to hundreds vs millions for PTY output), so the cost of
        // per-event flushing is negligible and ensures no events are lost if the
        // server crashes or is stopped abruptly. A flush that fails leaves the
        // record to reach the file later, after other writers' blocks: out of
        // the session's order, so it is reported too.
        writer_guard.flush_current_block().with_context(|| {
            format!("Failed to flush event {event_idx} to AHR for session {session_id}")
        })?;

        trace!(
            session_id = %session_id,
            event_idx = event_idx,
            "Wrote event to AHR"
        );

        Ok(())
    }

    /// Durably append one event index at most once.
    ///
    /// Delivery finalization can commit in SQL immediately before a process
    /// crash. Recovery therefore replays this projection. The AHR event index
    /// is the SQL session cursor minus one; an existing matching record is an
    /// idempotent success, while a different payload at that index is a hard
    /// integrity error. The block flush is part of success for this strict
    /// path, so callers never checkpoint an unflushed mirror.
    pub fn write_event_once(
        &self,
        session_id: &str,
        event: &SessionEvent,
        event_idx: u32,
    ) -> Result<bool> {
        if !self.policy.writes_to_ahr() {
            return Ok(false);
        }

        let _file_lock = self.lock_session_events(session_id)?;
        let writer = self.get_or_create_writer(session_id)?;
        let mut writer_guard = writer.lock().map_err(|error| {
            anyhow::anyhow!("AHR writer lock poisoned for session {session_id}: {error}")
        })?;
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing AHR before idempotence scan for {session_id}"))?;

        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let expected_payload = session_event_payload(event, event_idx, session_id);
        let expected_tag = session_event_kind_tag(event);
        let mut existing: Option<(u8, Vec<u8>)> = None;
        let mut matching_index_count = 0_usize;
        if events_path.exists() {
            let mut reader = AhrReader::new(&events_path).with_context(|| {
                format!("opening AHR idempotence scan at {}", events_path.display())
            })?;
            reader
                .visit_agent_event_records(|_timestamp, candidate_idx, tag, payload| {
                    if candidate_idx == event_idx {
                        matching_index_count += 1;
                        existing = Some((tag, payload.to_vec()));
                    }
                    Ok(())
                })
                .with_context(|| {
                    format!(
                        "scanning AHR idempotence index at {}",
                        events_path.display()
                    )
                })?;
        }
        if let Some((tag, payload)) = existing {
            anyhow::ensure!(
                matching_index_count == 1,
                "AHR event index {event_idx} for session {session_id} occurs \
                 {matching_index_count} times"
            );
            anyhow::ensure!(
                tag == expected_tag && payload == expected_payload,
                "AHR event index {event_idx} for session {session_id} contains different data"
            );
            return Ok(false);
        }

        writer_guard
            .append_record(session_event_to_record(event, event_idx, session_id))
            .with_context(|| {
                format!("appending event {event_idx} to AHR for session {session_id}")
            })?;
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing event {event_idx} for session {session_id}"))?;
        Ok(true)
    }

    /// Durably append one delivery projection with its stable journal identity.
    ///
    /// Under `AhrOnly`, ordinary events do not occupy `session_events` rows, so
    /// the SQL sequence of a finalized delivery can already exist as an AHR
    /// event index. The reserved JSON fields let recovery find the exact
    /// operation/event pair after a crash while remaining transparent to
    /// `SessionEvent` readers. Indexed policies retain the stricter SQL/AHR
    /// cursor equality; AHR-only projection selects the next free index.
    pub fn write_delivery_event_once(
        &self,
        session_id: &str,
        event: &SessionEvent,
        operation_id: &str,
        operation_event_index: usize,
        preferred_event_idx: u32,
    ) -> Result<(bool, u32)> {
        if !self.policy.writes_to_ahr() {
            return Ok((false, preferred_event_idx));
        }

        let _file_lock = self.lock_session_events(session_id)?;
        let operation_event_index = u64::try_from(operation_event_index)
            .context("delivery operation event index exceeds AHR metadata")?;
        // `preferred_event_idx` rather than the index this record may end up at:
        // the payload has to be rebuildable from the caller's arguments alone,
        // because the identity scan below compares a stored payload against a
        // freshly built one. The index the record is finally written at is
        // carried by the `RecAgentEvent` header, which is where every reader
        // takes it from.
        let expected_payload = delivery_event_payload(
            event,
            preferred_event_idx,
            session_id,
            operation_id,
            operation_event_index,
        )?;
        let expected_tag = session_event_kind_tag(event);
        let writer = self.get_or_create_writer(session_id)?;
        let mut writer_guard = writer.lock().map_err(|error| {
            anyhow::anyhow!("AHR writer lock poisoned for session {session_id}: {error}")
        })?;
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing AHR before delivery scan for {session_id}"))?;

        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let mut identity_matches = Vec::new();
        let mut preferred_occupied = false;
        let mut preferred_holds_a_delivery = false;
        let mut maximum_event_idx = None::<u32>;
        if events_path.exists() {
            let mut reader = AhrReader::new(&events_path).with_context(|| {
                format!("opening AHR delivery scan at {}", events_path.display())
            })?;
            reader
                .visit_agent_event_records(|_timestamp, candidate_idx, tag, payload| {
                    maximum_event_idx = Some(
                        maximum_event_idx
                            .map_or(candidate_idx, |current| current.max(candidate_idx)),
                    );
                    if candidate_idx == preferred_event_idx {
                        preferred_occupied = true;
                        preferred_holds_a_delivery |= delivery_event_identity(payload).is_some();
                    }
                    if delivery_event_identity(payload).is_some_and(
                        |(candidate_id, candidate_index)| {
                            candidate_id == operation_id && candidate_index == operation_event_index
                        },
                    ) {
                        identity_matches.push((candidate_idx, tag, payload.to_vec()));
                    }
                    Ok(())
                })
                .with_context(|| {
                    format!(
                        "scanning AHR delivery identities at {}",
                        events_path.display()
                    )
                })?;
        }

        anyhow::ensure!(
            identity_matches.len() <= 1,
            "AHR delivery identity {operation_id}/{operation_event_index} for session \
             {session_id} occurs {} times",
            identity_matches.len()
        );
        if let Some((event_idx, tag, payload)) = identity_matches.pop() {
            anyhow::ensure!(
                tag == expected_tag && payload == expected_payload,
                "AHR delivery identity {operation_id}/{operation_event_index} for session \
                 {session_id} contains different data"
            );
            return Ok((false, event_idx));
        }

        let event_idx = if preferred_occupied {
            // Under the indexed policy the SQL delivery sequence names the AHR
            // index. Another DELIVERY at that index means the two records
            // disagree, which must not be papered over. A non-delivery record
            // there means the file is shared with the recording aggregator,
            // which writes a recorder-attached session's history under the
            // AHR-only rule: then the delivery takes the next free index like
            // any AHR-only projection, and its identity (scanned above) is
            // what makes the write idempotent. The aggregator allocates its
            // own indexes from the file by the same rule
            // ([`Self::append_event`]), so it continues after this record.
            anyhow::ensure!(
                !self.policy.writes_to_sqlite() || !preferred_holds_a_delivery,
                "AHR event index {preferred_event_idx} for session {session_id} contains \
                 data outside delivery identity {operation_id}/{operation_event_index}"
            );
            maximum_event_idx.and_then(|index| index.checked_add(1)).ok_or_else(|| {
                anyhow::anyhow!("AHR event index space exhausted for {session_id}")
            })?
        } else {
            preferred_event_idx
        };
        writer_guard
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                event_idx,
                expected_tag,
                expected_payload,
            )))
            .with_context(|| {
                format!(
                    "appending delivery {operation_id}/{operation_event_index} to AHR for \
                     session {session_id}"
                )
            })?;
        writer_guard.flush_current_block().with_context(|| {
            format!(
                "flushing delivery {operation_id}/{operation_event_index} for session {session_id}"
            )
        })?;
        Ok((true, event_idx))
    }

    /// Append an already-decoded AHR `Record` to the session's events file.
    ///
    /// Used by the M10 upstream-append REST endpoint, which receives raw
    /// AHR record frames produced by a remote daemon and persists them
    /// verbatim to the same per-session `events.ahr` the local writer
    /// uses. Bypasses `policy.writes_to_ahr()` because upstream callers
    /// already filtered.
    pub fn write_raw_record(&self, session_id: &str, record: Record) -> Result<()> {
        let _file_lock = self.lock_session_events(session_id)?;
        self.write_raw_record_locked(session_id, record)
    }

    /// Write `records` in order under one acquisition of the session's events
    /// lock, for an upload's batch: the batch lands contiguously even when a
    /// retransmission of it runs at the same time. Blocking. Returns how many
    /// were written and, if one failed, why (the rest are not written).
    pub fn write_raw_records(
        &self,
        session_id: &str,
        records: Vec<Record>,
    ) -> (usize, Option<anyhow::Error>) {
        let _file_lock = match self.lock_session_events(session_id) {
            Ok(lock) => lock,
            Err(error) => return (0, Some(error)),
        };
        self.write_raw_records_locked(session_id, records)
    }

    /// [`Self::write_raw_records`] if `precondition` still holds once the
    /// session's events lock is held: `None`, with nothing written, when it
    /// does not. The check runs under the lock every writer and every
    /// generation change of the session takes (HHP-M5: an append re-checks
    /// that its session's facts did not change since it read them,
    /// [`crate::ingest_facts`]). Blocking.
    pub fn write_raw_records_if(
        &self,
        session_id: &str,
        records: Vec<Record>,
        precondition: impl FnOnce() -> bool,
    ) -> Option<(usize, Option<anyhow::Error>)> {
        let _file_lock = match self.lock_session_events(session_id) {
            Ok(lock) => lock,
            Err(error) => return Some((0, Some(error))),
        };
        if !precondition() {
            return None;
        }
        Some(self.write_raw_records_locked(session_id, records))
    }

    /// [`Self::write_raw_record`] for a caller that holds the events lock.
    fn write_raw_record_locked(&self, session_id: &str, record: Record) -> Result<()> {
        match self.write_raw_records_locked(session_id, vec![record]) {
            (_, Some(error)) => Err(error),
            (_, None) => Ok(()),
        }
    }

    /// Write `records` as one batch for a caller that holds the events lock:
    /// one writer lookup and one flush, so the batch becomes one AHR block
    /// (more only when it exceeds the writer's block size), instead of a
    /// registry lookup, a Brotli encoder and a `write(2)` per record (HHP-M5,
    /// audit row I7). Returns how many records reached the file and, if a
    /// step failed, why: a record counts once the block holding it was
    /// written, so a failed flush never reports records the file lacks.
    fn write_raw_records_locked(
        &self,
        session_id: &str,
        records: Vec<Record>,
    ) -> (usize, Option<anyhow::Error>) {
        if records.is_empty() {
            return (0, None);
        }
        let writer = match self.get_or_create_writer(session_id) {
            Ok(writer) => writer,
            Err(error) => return (0, Some(error)),
        };
        let mut writer_guard = match writer.lock() {
            Ok(guard) => guard,
            Err(error) => {
                return (
                    0,
                    Some(anyhow::anyhow!(
                        "AHR writer lock poisoned for session {session_id}: {error}"
                    )),
                );
            }
        };
        // Every holder of the events lock leaves the writer flushed, so the
        // count below starts from an empty buffer; flush defensively anyway.
        if let Err(error) = writer_guard.flush_current_block() {
            return (
                0,
                Some(error.context(format!("flushing AHR writer of {session_id}"))),
            );
        }
        let base = writer_guard.records_flushed();
        let mut failure = None;
        for record in records {
            if let Err(error) = writer_guard.append_record(record) {
                failure =
                    Some(error.context(format!("appending raw record for session {session_id}")));
                break;
            }
        }
        if failure.is_none() {
            if let Err(error) = writer_guard.flush_current_block() {
                failure =
                    Some(error.context(format!("flushing raw records of session {session_id}")));
            }
        }
        let written = usize::try_from(writer_guard.records_flushed() - base).unwrap_or(usize::MAX);
        (written, failure)
    }

    /// Flush the writer's buffer for a session without removing it.
    /// This ensures all buffered events are written to disk while allowing
    /// further events to be written (e.g., post-completion status transitions).
    pub fn flush_session(&self, session_id: &str) {
        if !self.policy.writes_to_ahr() {
            return;
        }
        let Ok(_file_lock) = self.lock_session_events(session_id) else {
            warn!(session_id = %session_id, "Failed to lock AHR events for flush");
            return;
        };
        self.flush_session_locked(session_id);
    }

    /// [`Self::flush_session`], ungated by the storage policy, for a caller
    /// that holds the events lock.
    fn flush_session_locked(&self, session_id: &str) {
        if let Ok(writers) = self.writers.lock() {
            if let Some(cached) = writers.map.get(session_id) {
                if let Ok(mut w) = cached.writer.lock() {
                    if let Err(e) = w.flush_current_block() {
                        warn!(session_id = %session_id, error = %e, "Failed to flush AHR writer");
                    } else {
                        debug!(session_id = %session_id, "Flushed AHR events writer");
                    }
                }
            }
        }
    }

    /// The bytes of a session's `events.ahr`, `None` when it has none.
    ///
    /// Read under the session's events lock after flushing its cached
    /// writer, so the copy ends at a block boundary: every block a writer
    /// had buffered is in it, and no append lands half-way through it. Not
    /// gated on the storage policy: an uploaded recording
    /// ([`Self::write_raw_record`]) is stored whatever the policy says.
    pub fn read_session_file(&self, session_id: &str) -> Result<Option<Vec<u8>>> {
        anyhow::ensure!(
            is_safe_session_id_component(session_id),
            "refusing to read AHR events for unsafe session_id"
        );
        // Checked before locking, which would create the session's directory:
        // a read never creates anything. A writer that has not flushed its
        // first block has not created the file yet either.
        let has_writer =
            self.writers.lock().is_ok_and(|writers| writers.map.contains_key(session_id));
        if !has_writer && !events_ahr_path(&self.recordings_dir, session_id).exists() {
            return Ok(None);
        }
        let _file_lock = self.lock_session_events(session_id)?;
        if let Ok(writers) = self.writers.lock() {
            if let Some(cached) = writers.map.get(session_id) {
                if let Ok(mut writer) = cached.writer.lock() {
                    writer.flush_current_block().with_context(|| {
                        format!("flushing the AHR writer of session {session_id}")
                    })?;
                }
            }
        }
        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        match std::fs::read(&events_path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(anyhow::Error::new(error).context(format!("reading {}", events_path.display())))
            }
        }
    }

    /// Empty a session's `events.ahr` so its recording can be uploaded again
    /// from the first frame (Fleet-Session-Archive.md §3, "The key": a
    /// re-import truncates the recording).
    ///
    /// Under the session's events lock, the cached writer is dropped first
    /// (its buffered records are flushed into the file about to go, never
    /// into the new one), then the file is removed; the next append opens a
    /// fresh writer on a new file. A writer that another registry (another
    /// process) cached sees the file replaced and reopens it too
    /// ([`Self::get_or_create_writer`]). Not gated on the storage policy, like
    /// [`Self::write_raw_record`], which the upload writes through. A missing
    /// file is not an error.
    pub fn truncate_session(&self, session_id: &str) -> Result<()> {
        let _file_lock = self.lock_session_events(session_id)?;
        self.truncate_session_locked(session_id)
    }

    /// [`Self::truncate_session`] for a caller that holds the events lock.
    fn truncate_session_locked(&self, session_id: &str) -> Result<()> {
        let removed = self
            .writers
            .lock()
            .map_err(|e| anyhow::anyhow!("AHR writer registry lock poisoned: {}", e))?
            .map
            .remove(session_id);
        drop(removed);
        // The recreated file may reuse the removed one's inode.
        self.forget_index_cursor(session_id);
        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let removed = match std::fs::remove_file(&events_path) {
            Ok(()) => {
                debug!(session_id = %session_id, "Truncated AHR events for a re-import");
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(anyhow::Error::new(error).context(format!(
                "removing {} for a re-import",
                events_path.display()
            ))),
        };
        // After the file is gone and before the lock is released: a fold that
        // began after this count read the recording as it is now, and one that
        // began before it does not write the row of the recording that went
        // ([`crate::recording_summaries`]).
        if let Some(maintainer) = self.recording_summaries.get() {
            maintainer.truncated(session_id);
        }
        removed
    }

    /// Flush and close a session's cached writer, releasing its `events.ahr`
    /// descriptor (Auto-Daemonization.md § "Event writer lifetime").
    ///
    /// Called when the session ends: its recording is finalized, it records a
    /// terminal status, or its recorder's connection closes. Closing seals
    /// nothing: a later write (a post-completion status transition, a
    /// recorder reconnecting) reopens the file in append mode after the
    /// records already in it. A session with no cached writer is left alone
    /// without taking its events lock, which would create its directory. Not
    /// gated on the storage policy, because [`Self::write_raw_record`] caches
    /// writers whatever the policy says.
    pub fn finalize_session(&self, session_id: &str) {
        if !self.has_cached_writer(session_id) {
            return;
        }
        let Ok(_file_lock) = self.lock_session_events(session_id) else {
            warn!(session_id = %session_id, "Failed to lock AHR events for finalization");
            return;
        };
        self.finalize_session_locked(session_id);
    }

    /// Whether a writer for `session_id` is cached.
    fn has_cached_writer(&self, session_id: &str) -> bool {
        self.writers.lock().is_ok_and(|writers| writers.map.contains_key(session_id))
    }

    /// [`Self::finalize_session`] for a caller that holds the events lock.
    fn finalize_session_locked(&self, session_id: &str) {
        let removed = match self.writers.lock() {
            Ok(mut writers) => writers.map.remove(session_id),
            Err(error) => {
                warn!(session_id = %session_id, error = %error, "AHR writer registry lock poisoned");
                return;
            }
        };
        if let Some(cached) = removed {
            self.close_cached_writer(session_id, cached);
            debug!(session_id = %session_id, "Finalized AHR events writer");
        }
        // Bounds the cursors by the live sessions; a later append reads the
        // file once.
        self.forget_index_cursor(session_id);
    }

    /// Evict least-recently-used writers until the cache has room for one
    /// more under the cap ([`Self::max_cached_writers`]).
    ///
    /// The caller holds the registry mutex and the events lock of the session
    /// whose writer it is about to cache, never of the ones evicted here. A writer is
    /// evicted only while its own session's events lock can be taken without
    /// waiting: it is flushed and closed under that lock, so no record is
    /// lost and no block lands in the middle of another writer's append (in
    /// this process or another sharing the recordings directory). A writer
    /// whose session is mid-write holds that lock and is skipped; waiting for
    /// it here, with the registry mutex held, could deadlock. When every
    /// older writer is busy the cache briefly exceeds the cap, and the next
    /// open evicts again.
    ///
    /// The evicted writers are returned, each with its session's events lock,
    /// for the caller to close once it has released the registry mutex.
    #[must_use = "evicted writers are closed by the caller, after the registry mutex"]
    fn evict_least_recently_used(&self, writers: &mut WriterCache) -> Vec<Eviction> {
        let mut evicted = Vec::new();
        if writers.map.len() < self.max_cached_writers {
            return evicted;
        }
        let mut candidates: Vec<(u64, String)> = writers
            .map
            .iter()
            .map(|(session_id, cached)| (cached.last_used, session_id.clone()))
            .collect();
        candidates.sort_unstable();
        for (_, session_id) in candidates {
            if writers.map.len() < self.max_cached_writers {
                return evicted;
            }
            let lock_path = self.recordings_dir.join(&session_id).join("events.ahr.lock");
            let lock = match OpenOptions::new().read(true).write(true).open(&lock_path) {
                Ok(lock) => Some(lock),
                // The session's directory is gone (its recording was removed):
                // the writer's file is unlinked, nothing can append to it any
                // more, and there is no lock left to coordinate on.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    debug!(
                        session_id = %session_id,
                        error = %error,
                        "Cannot open the AHR events lock of an eviction candidate; keeping it"
                    );
                    continue;
                }
            };
            if let Some(lock) = lock.as_ref() {
                if FileExt::try_lock_exclusive(lock).is_err() {
                    continue;
                }
            }
            if let Some(cached) = writers.map.remove(&session_id) {
                debug!(session_id = %session_id, "Evicting idle AHR events writer");
                evicted.push(Eviction {
                    session_id,
                    cached,
                    _lock: lock,
                });
            }
        }
        if writers.map.len() >= self.max_cached_writers {
            debug!(
                cached = writers.map.len(),
                cap = self.max_cached_writers,
                "Every AHR events writer older than the new one is busy; the cache is over its cap"
            );
        }
        evicted
    }
}

/// A writer evicted from the cache, with its session's events lock, to be
/// closed by [`Eviction::close`] after the registry mutex is released.
struct Eviction {
    session_id: String,
    cached: CachedWriter,
    /// The session's `events.ahr.lock`, held until the writer is closed, so
    /// nothing appends to the file or reopens it meanwhile; `None` when the
    /// session's directory is gone.
    _lock: Option<File>,
}

impl Eviction {
    /// Flush and close the writer, then release the session's events lock
    /// (closing the lock's descriptor releases it, after the writer is closed).
    fn close(self, registry: &AhrEventWriterRegistry) {
        let Self {
            session_id,
            cached,
            _lock,
        } = self;
        registry.close_cached_writer(&session_id, cached);
        drop(_lock);
    }
}

impl AhrEventWriterRegistry {
    /// Flush a writer removed from the cache and close it, for a caller that
    /// holds its session's events lock and not the registry mutex.
    ///
    /// The explicit flush reports a failure; dropping the writer then closes
    /// its descriptor (its `Drop` retries a failed flush, syncs the file and
    /// writes its tail hint). Only the cache held the writer outside a write,
    /// and every write holds the events lock the caller holds, so this is the
    /// last reference.
    fn close_cached_writer(&self, session_id: &str, cached: CachedWriter) {
        #[cfg(feature = "test-support")]
        self.pause_before_close(session_id);
        close_cached_writer(session_id, cached);
    }
}

/// Flush a writer removed from the cache and close it, for a caller that
/// holds its session's events lock.
///
/// The explicit flush reports a failure; dropping the writer then closes its
/// descriptor (its `Drop` retries a failed flush and syncs the file). Only the
/// cache held the writer outside a write, and every write holds the events
/// lock the caller holds, so this is the last reference.
fn close_cached_writer(session_id: &str, cached: CachedWriter) {
    if let Ok(mut writer) = cached.writer.lock() {
        if let Err(error) = writer.flush_current_block() {
            warn!(session_id = %session_id, error = %error, "Failed to flush AHR writer before closing it");
        }
    }
    drop(cached);
}

/// A session's events lock, held by [`AhrEventWriterRegistry::lock_session`]
/// until dropped, and the writes its holder makes under it.
///
/// Every method writes without locking again: the holder already excludes
/// every other writer of the session, in this process and in any other that
/// shares the recordings directory.
pub struct SessionEventsGuard {
    registry: Arc<AhrEventWriterRegistry>,
    session_id: String,
    /// The advisory lock on `events.ahr.lock`; closing it releases the lock.
    _file_lock: EventsLock,
}

impl SessionEventsGuard {
    /// [`AhrEventWriterRegistry::write_raw_record`] under this guard.
    pub fn write_raw_record(&self, record: Record) -> Result<()> {
        self.registry.write_raw_record_locked(&self.session_id, record)
    }

    /// [`AhrEventWriterRegistry::write_raw_records`] under this guard: the
    /// batch as one AHR block. Returns how many records reached the file and,
    /// if a step failed, why.
    pub fn write_raw_records(&self, records: Vec<Record>) -> (usize, Option<anyhow::Error>) {
        self.registry.write_raw_records_locked(&self.session_id, records)
    }

    /// Flush the session's cached writer, if any, under this guard.
    pub fn flush(&self) {
        self.registry.flush_session_locked(&self.session_id);
    }

    /// [`AhrEventWriterRegistry::truncate_session`] under this guard.
    pub fn truncate(&self) -> Result<()> {
        self.registry.truncate_session_locked(&self.session_id)
    }

    /// [`AhrEventWriterRegistry::finalize_session`] under this guard.
    pub fn finalize(&self) {
        self.registry.finalize_session_locked(&self.session_id);
    }
}

/// Test hooks that make the interleavings of an imported session's recording
/// routes and its re-import deterministic (`tests/session_import_api.rs`):
/// a test learns when a session's events lock is contended, and can hold
/// the next holder of that lock inside its critical section. Inert unless a
/// test installs them; compiled only with the `test-support` feature.
#[cfg(feature = "test-support")]
pub mod test_hooks {
    use std::sync::Arc;

    use tokio::sync::{Notify, mpsc};

    #[derive(Default)]
    pub(super) struct Hooks {
        pub(super) lock_waits: Option<mpsc::UnboundedSender<String>>,
        pub(super) pauses: Vec<(String, Arc<LockPause>)>,
        pub(super) open_pauses: Vec<(String, Arc<OpenPause>)>,
        pub(super) close_pauses: Vec<(String, Arc<OpenPause>)>,
    }

    /// Holds the next opening of a session's writer just before it opens
    /// `events.ahr` (see
    /// [`super::AhrEventWriterRegistry::pause_next_writer_open`]): the
    /// stand-in for a reopen that reads a large recording. Blocking, as the
    /// open is.
    #[derive(Default)]
    pub struct OpenPause {
        state: std::sync::Mutex<(bool, bool)>,
        changed: std::sync::Condvar,
    }

    impl OpenPause {
        /// Block until the paused opener has reached the open, or `limit`
        /// passed; whether it did.
        pub fn wait_held(&self, limit: std::time::Duration) -> bool {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let (guard, _) = self
                .changed
                .wait_timeout_while(guard, limit, |(held, _)| !*held)
                .unwrap_or_else(|p| p.into_inner());
            guard.0
        }

        /// Let the paused opener continue.
        pub fn release(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.1 = true;
            self.changed.notify_all();
        }

        pub(super) fn pause(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.0 = true;
            self.changed.notify_all();
            let _released = self
                .changed
                .wait_while(guard, |(_, released)| !*released)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Holds the next holder of a session's events lock right after it
    /// acquired the lock (see
    /// [`super::AhrEventWriterRegistry::pause_next_lock_holder`]).
    #[derive(Default)]
    pub struct LockPause {
        held: Notify,
        release: Notify,
    }

    impl LockPause {
        /// Resolves once the paused holder holds the lock.
        pub async fn held(&self) {
            self.held.notified().await;
        }

        /// Let the paused holder continue.
        pub fn release(&self) {
            self.release.notify_one();
        }

        pub(super) async fn pause(&self) {
            self.held.notify_one();
            self.release.notified().await;
        }
    }
}

#[cfg(feature = "test-support")]
impl AhrEventWriterRegistry {
    /// Report, on the returned channel, the session id of every acquisition
    /// of an events lock that finds it held and has to wait.
    pub fn observe_lock_waits(&self) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.lock_waits = Some(sender);
        }
        receiver
    }

    /// Hold the next [`Self::lock_session`] caller for `session_id` right
    /// after it acquired the lock, until the returned pause is released.
    pub fn pause_next_lock_holder(&self, session_id: &str) -> Arc<test_hooks::LockPause> {
        let pause = Arc::new(test_hooks::LockPause::default());
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.pauses.push((session_id.to_string(), Arc::clone(&pause)));
        }
        pause
    }

    /// Hold the next opening of `session_id`'s writer just before it opens
    /// `events.ahr`, until the returned pause is released.
    pub fn pause_next_writer_open(&self, session_id: &str) -> Arc<test_hooks::OpenPause> {
        let pause = Arc::new(test_hooks::OpenPause::default());
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.open_pauses.push((session_id.to_string(), Arc::clone(&pause)));
        }
        pause
    }

    /// Hold the next closing of `session_id`'s cached writer (an eviction,
    /// a replacement or a finalize) just before it flushes and syncs, until
    /// the returned pause is released: the stand-in for a slow `fsync`.
    pub fn pause_next_writer_close(&self, session_id: &str) -> Arc<test_hooks::OpenPause> {
        let pause = Arc::new(test_hooks::OpenPause::default());
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.close_pauses.push((session_id.to_string(), Arc::clone(&pause)));
        }
        pause
    }

    fn pause_before_close(&self, session_id: &str) {
        let pause = self.hooks.lock().ok().and_then(|mut hooks| {
            let index = hooks.close_pauses.iter().position(|(id, _)| id == session_id)?;
            Some(hooks.close_pauses.remove(index).1)
        });
        if let Some(pause) = pause {
            pause.pause();
        }
    }

    fn pause_before_open(&self, session_id: &str) {
        let pause = self.hooks.lock().ok().and_then(|mut hooks| {
            let index = hooks.open_pauses.iter().position(|(id, _)| id == session_id)?;
            Some(hooks.open_pauses.remove(index).1)
        });
        if let Some(pause) = pause {
            pause.pause();
        }
    }

    fn observe_lock_wait(&self, session_id: &str) {
        if let Ok(hooks) = self.hooks.lock() {
            if let Some(sender) = hooks.lock_waits.as_ref() {
                let _ = sender.send(session_id.to_string());
            }
        }
    }

    async fn pause_after_lock(&self, session_id: &str) {
        let pause = self.hooks.lock().ok().and_then(|mut hooks| {
            let index = hooks.pauses.iter().position(|(id, _)| id == session_id)?;
            Some(hooks.pauses.remove(index).1)
        });
        if let Some(pause) = pause {
            pause.pause().await;
        }
    }
}

/// This process's session trust class, resolved once from the
/// executor-propagated environment marker.
///
/// # Why the environment and not a parameter
///
/// Because the class is **fixed at launch** and the registry is per *server*
/// while the class is per *session* — threading it through
/// `AhrEventWriterRegistry::new` would put a per-session fact in a per-server
/// value and would still have to come from somewhere. The marker
/// (`ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV`) exists for exactly
/// this: its own doc comment says it is "one spelling, in one place" because
/// unrelated call sites read it, and `llm-api-proxy` already resolves its class
/// the same way.
///
/// `SessionTrustClass::from_env` is **fail-safe**: anything other than an
/// explicitly falsy or absent marker reads as a grant, so a marker whose
/// spelling drifts errs toward the stricter class rather than toward recording
/// payloads.
///
/// Resolved once rather than per record: a class that could change between two
/// records of one session would make the stream half-redacted, which is worse
/// than either consistent answer.
fn process_session_trust_class() -> &'static SessionTrustClass {
    static CLASS: OnceLock<SessionTrustClass> = OnceLock::new();
    CLASS.get_or_init(SessionTrustClass::from_env)
}

/// The AHR event-stream payload for one `SessionEvent`.
///
/// **The one funnel.** Every payload this module writes, and every payload it
/// builds to *compare* against one already on disk, comes from here — see
/// [`AhrEventWriterRegistry::write_event_once`], whose idempotence scan would
/// raise a hard integrity error if the two disagreed.
///
/// TPWI **M29** unit D2: the payload is built through
/// `ah_third_party_sinks::ahr_event_stream::event_stream_payload`, so the
/// `ahr_event_stream` plane's boundary is on the write path rather than beside
/// it. For a trusted-local session the bytes are `serde_json::to_vec(event)`
/// exactly as before; for a session under a third-party grant they are the
/// event's tag, index, correlation digest, length and SHA-256 — which is the
/// *metadata/hash-only* construction
/// `platform/specs/Third-Party-Web-Integration.md` §"Data handling, no-store,
/// and redaction" permits, and which supplies the thing that section recorded as
/// missing — "a tag type on a third-party payload whose only constructor takes
/// the trust class".
///
/// It closes **this** writer and says so narrowly: other crates append AHR
/// agent-event records without coming through here and serialize the event
/// themselves (`ah-tui`'s `write_session_event_record`, `ah-recorder`'s PTY
/// link-span and passthrough writers), so the published bullet reads PARTIALLY
/// ENFORCED and names them.
fn session_event_payload(event: &SessionEvent, event_idx: u32, session_id: &str) -> Vec<u8> {
    let serialized = serde_json::to_vec(event).unwrap_or_else(|_| b"{}".to_vec());
    event_stream_payload(
        process_session_trust_class(),
        session_event_kind_tag(event),
        event_idx,
        session_id,
        &serialized,
    )
}

/// Convert a `SessionEvent` to an AHR `Record`.
///
/// The payload comes from [`session_event_payload`]: the full serialized
/// `SessionEvent` for a trusted-local session, and a redaction-by-construction
/// summary for a session under a third-party grant. The `event_kind_tag` is
/// unchanged in both cases, so every reader that filters on the tag before
/// decoding keeps working.
fn session_event_to_record(event: &SessionEvent, event_idx: u32, session_id: &str) -> Record {
    let tag = session_event_kind_tag(event);
    let payload = session_event_payload(event, event_idx, session_id);

    Record::AgentEvent(RecAgentEvent::new(now_ns(), event_idx, tag, payload))
}

fn delivery_event_payload(
    event: &SessionEvent,
    event_idx: u32,
    session_id: &str,
    operation_id: &str,
    operation_event_index: u64,
) -> Result<Vec<u8>> {
    // TPWI M29 unit D2: the SAME funnel as the ordinary event path, so the
    // delivery projection is not a second writer that escapes the boundary.
    // The two reserved fields are inserted AFTER the redaction, into whichever
    // JSON object it produced — the serialized event for a trusted-local
    // session, the summary for a granted one — so `delivery_event_identity`
    // reads them back in both classes and the identity scan is unaffected.
    let payload = session_event_payload(event, event_idx, session_id);
    let mut value = serde_json::from_slice::<serde_json::Value>(&payload)
        .context("the AHR event-stream payload is not JSON")?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("the AHR event-stream payload is not a JSON object"))?;
    object.insert(
        DELIVERY_OPERATION_ID_FIELD.to_string(),
        serde_json::Value::String(operation_id.to_string()),
    );
    object.insert(
        DELIVERY_EVENT_INDEX_FIELD.to_string(),
        serde_json::Value::Number(operation_event_index.into()),
    );
    Ok(serde_json::to_vec(&value)?)
}

/// Whether `payload` is a delivery's record: a JSON object whose top-level
/// keys hold the journal's reserved fields ([`delivery_event_identity`]).
/// The byte scan only skips the parse for the records that cannot be one; a
/// record whose text merely names a field (a user's message quoting it) is no
/// delivery (third review of milestone M16, gap 2).
fn is_delivery_record(payload: &[u8]) -> bool {
    payload
        .windows(DELIVERY_OPERATION_ID_FIELD.len())
        .any(|window| window == DELIVERY_OPERATION_ID_FIELD.as_bytes())
        && delivery_event_identity(payload).is_some()
}

fn delivery_event_identity(payload: &[u8]) -> Option<(String, u64)> {
    let value = serde_json::from_slice::<serde_json::Value>(payload).ok()?;
    let object = value.as_object()?;
    Some((
        object.get(DELIVERY_OPERATION_ID_FIELD)?.as_str()?.to_string(),
        object.get(DELIVERY_EVENT_INDEX_FIELD)?.as_u64()?,
    ))
}

/// Reconstruct session events from an AHR events file.
///
/// Reads all `AgentEvent` records from the file and deserializes them back
/// to `SessionEvent`. Events that fail to deserialize are skipped with a
/// warning.
pub fn reconstruct_session_events(events_ahr_path: &Path) -> Result<Vec<SessionEvent>> {
    let mut session_events = Vec::new();
    visit_session_events(events_ahr_path, |event| session_events.push(event))?;

    debug!(
        path = %events_ahr_path.display(),
        event_count = session_events.len(),
        "Reconstructed session events from AHR"
    );

    Ok(session_events)
}

/// Visit decoded [`SessionEvent`] records in an AHR events file without
/// materializing the whole file in memory.
///
/// This is used by list/status surfaces that only need session metadata. Full
/// replay endpoints should keep using [`reconstruct_session_events`].
pub fn visit_session_events(
    events_ahr_path: &Path,
    mut visit: impl FnMut(SessionEvent),
) -> Result<usize> {
    visit_indexed_session_events(events_ahr_path, |_, event| visit(event))
}

/// [`visit_session_events`] with each record's `event_idx`, the number its
/// writer gave it (HHP-M4: an uploaded event's id on its session's
/// producer-numbered topic). The hub's own events mirrored into the
/// recording carry the hub's count instead, which can repeat a producer
/// number: a reader matches those to the session's stored rows.
pub fn visit_indexed_session_events(
    events_ahr_path: &Path,
    mut visit: impl FnMut(u32, SessionEvent),
) -> Result<usize> {
    if !events_ahr_path.exists() {
        debug!(
            path = %events_ahr_path.display(),
            "Events AHR file does not exist, returning empty event list"
        );
        return Ok(0);
    }

    let mut reader = AhrReader::new(events_ahr_path).with_context(|| {
        format!(
            "Failed to open events AHR file at {}",
            events_ahr_path.display()
        )
    })?;

    let mut count = 0;
    loop {
        let block_events = reader.read_next_block().with_context(|| {
            format!(
                "Failed to read events from AHR file at {}",
                events_ahr_path.display()
            )
        })?;
        let Some(block_events) = block_events else {
            break;
        };
        count += visit_block_session_events(events_ahr_path, block_events, &mut visit);
    }

    debug!(
        path = %events_ahr_path.display(),
        event_count = count,
        "Visited session events from AHR"
    );

    Ok(count)
}

/// Decode the [`SessionEvent`] records among one block's events, in order,
/// passing each to `visit` with the record's `event_idx` (the number its
/// writer gave it: an upload's producer sequence number, or the hub's own
/// count for an event it appended; not unique across writers). A record
/// that fails to deserialize is skipped with a warning. Returns how many
/// were visited.
fn visit_block_session_events(
    events_ahr_path: &Path,
    block_events: Vec<ah_recorder::ahr_events::AhrEvent>,
    visit: &mut impl FnMut(u32, SessionEvent),
) -> usize {
    let mut count = 0;
    for ahr_event in block_events {
        if let ah_recorder::ahr_events::AhrEvent::AgentEvent {
            payload, event_idx, ..
        } = ahr_event
        {
            match serde_json::from_slice::<SessionEvent>(&payload) {
                Ok(event) => {
                    count += 1;
                    visit(event_idx, event);
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        path = %events_ahr_path.display(),
                        "Failed to deserialize SessionEvent from AHR payload, skipping"
                    );
                }
            }
        }
    }
    count
}

/// A reader that follows a growing `events.ahr`, decoding only what was
/// appended since its last read: the hub's recording-backed SSE tail
/// (agent-harbor#667, where every open stream re-decoded the whole recording
/// twice a second).
///
/// Writers append whole Brotli blocks, each decodable on its own, so a read
/// resumes at the end of the last complete block it decoded. The reader keeps
/// the file open and remembers that offset: a recording that has not grown is
/// not decoded at all, and one that was replaced or shrank (a re-import,
/// [`AhrEventWriterRegistry::truncate_session`]) is read again from its
/// start. A block still being written is left for the next read.
pub struct SessionEventsTail {
    path: PathBuf,
    /// The file [`Self::offset`] belongs to, while it is held open. Held,
    /// like a cached writer's, so that its identity cannot be reused by a
    /// replacement while it is compared ([`FileIdentity`]); a reader that
    /// [`Self::release_file`]s it between reads relies on [`Self::head`]
    /// instead.
    file: Option<File>,
    /// The identity of the file [`Self::offset`] belongs to.
    identity: Option<FileIdentity>,
    /// The file's first [`TAIL_HEAD_LEN`] bytes when it was last decoded,
    /// to notice it was rewritten in place.
    head: Vec<u8>,
    /// The [`TAIL_HEAD_LEN`] bytes before [`Self::offset`] (fewer when it is
    /// closer to the start), to notice that a file with the same identity
    /// and first bytes is not the one read: a replacement given a freed
    /// identity, or a re-import of the same session's recording that
    /// diverged after its first block.
    boundary: Vec<u8>,
    /// The end of the last complete block decoded.
    offset: u64,
    /// The file's length at the last read.
    len: u64,
    /// The offset of a block that could not be decoded and the file's length
    /// then: until the file changes, reading it again would decode the same
    /// prefix only to stop there again.
    stalled: Option<(u64, u64)>,
    /// The session events in the file before [`Self::offset`].
    event_count: usize,
    #[cfg(test)]
    pub(crate) test_hooks: TailTestHooks,
}

/// What a test observes of a [`SessionEventsTail`]'s reads.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TailTestHooks {
    /// Reads that opened the file to decode blocks.
    pub(crate) decodes: Arc<AtomicUsize>,
    /// Blocks decoded, over all reads.
    pub(crate) blocks: Arc<AtomicUsize>,
    /// Called at the start of each read that decodes.
    pub(crate) before_decode: Option<Box<dyn Fn() + Send>>,
}

/// How many leading bytes of a recording, and bytes before the offset read
/// up to, [`SessionEventsTail`] compares to notice that it was rewritten in
/// place or replaced. The first block header's magic, version, header length
/// and first timestamp are 16 bytes, which a re-import of the same session
/// written in the same instant repeats; the compressed bytes after them do
/// not repeat unless the first block's events do.
const TAIL_HEAD_LEN: usize = 256;

/// The session events one [`SessionEventsTail::read_new`] found.
#[derive(Debug, Default)]
pub struct TailRead {
    /// The index of `events[0]` among all the session events of the file.
    pub first_index: usize,
    pub events: Vec<SessionEvent>,
}

/// Where a [`SessionEventsTail`] stopped, for a reader that keeps it across
/// processes ([`SessionEventsTail::resume`]): the recording summaries store
/// it with each summary (`crate::recording_summaries`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailPosition {
    /// The identity of the file read ([`file_identity_key`]).
    pub file_identity: String,
    /// Its first [`TAIL_HEAD_LEN`] bytes.
    pub head: Vec<u8>,
    /// The bytes before [`Self::offset`] ([`SessionEventsTail`]'s `boundary`).
    pub boundary: Vec<u8>,
    /// The end of the last complete block read.
    pub offset: u64,
    /// Whether the block at [`Self::offset`] could not be decoded.
    pub stalled: bool,
    /// The file's length at the read.
    pub len: u64,
}

/// What [`SessionEventsTail::read_new_blocks`] hands its visitor.
pub enum TailBlock {
    /// What was read before is forgotten: the blocks that follow start at
    /// the beginning of the file.
    Restart,
    /// The records of one complete block, in file order.
    Block(Vec<ah_recorder::ahr_events::AhrEvent>),
}

impl SessionEventsTail {
    /// A reader of `events_ahr_path` that has read nothing yet.
    pub fn new(events_ahr_path: PathBuf) -> Self {
        Self {
            path: events_ahr_path,
            file: None,
            identity: None,
            head: Vec::new(),
            boundary: Vec::new(),
            offset: 0,
            len: 0,
            stalled: None,
            event_count: 0,
            #[cfg(test)]
            test_hooks: TailTestHooks::default(),
        }
    }

    /// A reader of `events_ahr_path` that resumes where `position` says a
    /// reader of it stopped. Its first read decodes only what was appended
    /// since, if the file is the same one: the same identity, at least as
    /// long, with the same first bytes and the same bytes before the offset.
    /// Otherwise it starts with [`TailBlock::Restart`] and reads the file
    /// from its start.
    pub fn resume(events_ahr_path: PathBuf, position: &TailPosition) -> Self {
        let mut tail = Self::new(events_ahr_path);
        let Some(identity) = FileIdentity::from_key(&position.file_identity) else {
            return tail;
        };
        tail.identity = Some(identity);
        tail.head = position.head.clone();
        tail.boundary = position.boundary.clone();
        tail.offset = position.offset;
        tail.len = position.len;
        tail.stalled = position.stalled.then_some((position.offset, position.len));
        tail
    }

    /// Where the last read stopped; `None` before a read found the file.
    pub fn position(&self) -> Option<TailPosition> {
        Some(TailPosition {
            file_identity: self.identity.as_ref()?.key(),
            head: self.head.clone(),
            boundary: self.boundary.clone(),
            offset: self.offset,
            stalled: self.stalled.is_some(),
            len: self.len,
        })
    }

    /// The session events appended since the last read (on the first read,
    /// all of them). A file that does not exist yet has none.
    ///
    /// Blocking: decoding is proportional to the bytes appended.
    pub fn read_new(&mut self) -> Result<TailRead> {
        let path = self.path.clone();
        let mut restarted = false;
        let mut events = Vec::new();
        let mut count = 0;
        self.read_new_blocks(|block| match block {
            TailBlock::Restart => {
                restarted = true;
                events.clear();
                count = 0;
            }
            TailBlock::Block(block_events) => {
                count += visit_block_session_events(&path, block_events, &mut |_, event| {
                    events.push(event)
                });
            }
        })?;
        if restarted {
            self.event_count = 0;
        }
        let first_index = self.event_count;
        self.event_count += count;
        Ok(TailRead {
            first_index,
            events,
        })
    }

    /// Visit the complete blocks appended since the last read (on the first
    /// read, all of them), each as its records. [`TailBlock::Restart`] comes
    /// before any block whenever what was read before is forgotten: the file
    /// was replaced, shrank, was rewritten in place, or is gone. A file that
    /// does not exist yet has no blocks.
    ///
    /// Blocking: decoding is proportional to the bytes appended.
    pub fn read_new_blocks(&mut self, mut visit: impl FnMut(TailBlock)) -> Result<()> {
        self.read_new_blocks_at(|block, _| visit(block))
    }

    /// [`Self::read_new_blocks`], with each block's offset in the file (0
    /// with [`TailBlock::Restart`]): where a reader may start decoding to
    /// read that block and the ones after it (HHP-M6 checkpoints).
    pub fn read_new_blocks_at(&mut self, mut visit: impl FnMut(TailBlock, u64)) -> Result<()> {
        let mut reopened = false;
        let current = match FileIdentity::of(&self.path) {
            Ok(identity) => identity,
            Err(error) => {
                // Gone, or not identifiable (on Windows a removed file can
                // linger while delete-pending): let go of the handle, which
                // must never hold up a re-import.
                self.restart(None, None, &mut visit);
                if error.kind() == std::io::ErrorKind::NotFound {
                    return Ok(());
                }
                return Err(anyhow::Error::new(error).context(format!(
                    "Failed to identify events AHR file at {}",
                    self.path.display()
                )));
            }
        };
        if self.file.is_none() || self.identity.as_ref() != Some(&current) {
            let file = match File::open(&self.path) {
                Ok(file) => file,
                Err(error) => {
                    self.restart(None, None, &mut visit);
                    if error.kind() == std::io::ErrorKind::NotFound {
                        return Ok(());
                    }
                    return Err(anyhow::Error::new(error).context(format!(
                        "Failed to open events AHR file at {}",
                        self.path.display()
                    )));
                }
            };
            // The file was opened between two identifications naming the
            // same file, so it is that file; a replacement in between is
            // read at the next read.
            if FileIdentity::of(&self.path).ok().as_ref() != Some(&current) {
                self.restart(None, None, &mut visit);
                return Ok(());
            }
            if self.identity.as_ref() == Some(&current) {
                // The same file again, after [`Self::release_file`]; its
                // first bytes are compared below.
                self.file = Some(file);
                reopened = true;
            } else {
                self.restart(Some(file), Some(current), &mut visit);
            }
        }
        let Some(file) = &self.file else {
            return Ok(());
        };
        let len = file
            .metadata()
            .with_context(|| format!("Failed to stat events AHR file at {}", self.path.display()))?
            .len();
        self.len = len;
        if len < self.offset {
            // Truncated in place: read it again from its start.
            self.rewind(&mut visit);
        }
        if len == self.offset || self.stalled == Some((self.offset, len)) {
            // Nothing appended. A file opened again after
            // [`Self::release_file`] may be a replacement that was given the
            // freed identity, and a stalled one may have been rewritten in
            // place: their first bytes, and the bytes before the offset, tell.
            let Some(file) = &self.file else {
                return Ok(());
            };
            if self.offset == 0
                || !(reopened || self.stalled.is_some())
                || (head_matches(&self.path, file, len, &self.head)?
                    && boundary_matches(&self.path, file, self.offset, &self.boundary)?)
            {
                return Ok(());
            }
            self.rewind(&mut visit);
        }

        #[cfg(test)]
        {
            self.test_hooks.decodes.fetch_add(1, Ordering::SeqCst);
            if let Some(before_decode) = &self.test_hooks.before_decode {
                before_decode();
            }
        }

        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let read = self.decode_from_offset(&file, len, &mut visit);
        // Wherever the read stopped, even at a block it could not decode.
        // Unreadable, it is empty, which no later comparison matches: the
        // next read of the file starts again from its start.
        self.boundary = read_boundary(&self.path, &file, self.offset).unwrap_or_default();
        self.file = Some(file);
        read
    }

    /// [`Self::read_new_blocks`]'s decoding, of `file` (`len` bytes long) from
    /// [`Self::offset`].
    fn decode_from_offset(
        &mut self,
        file: &File,
        len: u64,
        visit: &mut impl FnMut(TailBlock, u64),
    ) -> Result<()> {
        let mut handle: &File = file;
        if self.offset > 0
            && (!head_matches(&self.path, file, len, &self.head)?
                || !boundary_matches(&self.path, file, self.offset, &self.boundary)?)
        {
            // Rewritten in place (a recorder that created its file again), or
            // another file than the one read: the offset is not a block
            // boundary of these contents.
            self.rewind(visit);
        }
        // Read again, now that a file that has grown has more bytes to
        // compare next time.
        self.head = read_head(&self.path, file, len)?;

        let mut retried = false;
        loop {
            let start = self.offset;
            handle.seek(SeekFrom::Start(start)).with_context(|| {
                format!(
                    "Failed to seek in events AHR file at {}",
                    self.path.display()
                )
            })?;
            let consumed = Rc::new(Cell::new(0));
            let mut reader = AhrReader::from_reader(CountingReader {
                inner: BufReader::new(handle),
                consumed: Rc::clone(&consumed),
            });
            let mut blocks = 0;
            let failure = loop {
                match reader.read_next_block() {
                    Ok(Some(block_events)) => {
                        #[cfg(test)]
                        self.test_hooks.blocks.fetch_add(1, Ordering::SeqCst);
                        blocks += 1;
                        // The end of the block before, where this one starts.
                        visit(TailBlock::Block(block_events), self.offset);
                        self.offset = start + consumed.get();
                    }
                    Ok(None) => break None,
                    // A block still being written: it runs to the end of the file.
                    Err(error)
                        if error.kind() == std::io::ErrorKind::UnexpectedEof
                            && start + consumed.get() >= len =>
                    {
                        break None;
                    }
                    Err(error) => break Some(error),
                }
            };
            let Some(error) = failure else {
                self.stalled = None;
                return Ok(());
            };
            if blocks == 0
                && start > 0
                && !retried
                && self.stalled.is_none_or(|(at, _)| at != start)
            {
                // The offset may no longer be a block boundary (the file
                // was rewritten to the same first bytes): read it again
                // from its start, once.
                debug!(
                    path = %self.path.display(),
                    error = %error,
                    "Unreadable AHR block after the tail's offset; reading the file again"
                );
                retried = true;
                self.rewind(visit);
                continue;
            }
            // The block at the offset cannot be decoded: leave it until the
            // file changes.
            self.stalled = Some((self.offset, len));
            if blocks == 0 && start == 0 {
                return Err(anyhow::Error::new(error).context(format!(
                    "Failed to read events from AHR file at {}",
                    self.path.display()
                )));
            }
            debug!(
                path = %self.path.display(),
                error = %error,
                "Stopped at an unreadable AHR block; returning the events before it"
            );
            return Ok(());
        }
    }

    /// Whether the last read stopped at a block that could not be decoded,
    /// so that what was read is only a prefix of the recording.
    pub fn is_stalled(&self) -> bool {
        self.stalled.is_some()
    }

    /// Close the file between reads, for a reader of many recordings that
    /// must not hold a descriptor for each. The next read opens it again and
    /// resumes if it is the same file with the same first bytes.
    pub fn release_file(&mut self) {
        self.file = None;
    }

    /// Forget what was read: the next read starts at the beginning of `file`.
    fn restart(
        &mut self,
        file: Option<File>,
        identity: Option<FileIdentity>,
        visit: &mut impl FnMut(TailBlock, u64),
    ) {
        self.file = file;
        self.identity = identity;
        self.head.clear();
        self.len = 0;
        self.rewind(visit);
    }

    /// Read the same file again from its start.
    fn rewind(&mut self, visit: &mut impl FnMut(TailBlock, u64)) {
        self.boundary.clear();
        self.offset = 0;
        self.stalled = None;
        self.event_count = 0;
        visit(TailBlock::Restart, 0);
    }
}

/// Whether the first bytes of `file` (`len` bytes long), at `path`, are
/// `stored`: as many as `stored` has, which is fewer than [`TAIL_HEAD_LEN`]
/// when the recording was shorter when `stored` was read, or when `stored`
/// is of a row written with a shorter head. A file shorter than `stored`, and
/// no `stored` at all, are not it.
fn head_matches(path: &Path, file: &File, len: u64, stored: &[u8]) -> Result<bool> {
    if stored.is_empty() || len < stored.len() as u64 {
        return Ok(false);
    }
    let mut handle: &File = file;
    let mut head = vec![0; stored.len()];
    handle
        .seek(SeekFrom::Start(0))
        .and_then(|_| handle.read_exact(&mut head))
        .with_context(|| format!("Failed to read events AHR file at {}", path.display()))?;
    Ok(head == stored)
}

/// Whether the bytes of `file` at `path` before `offset` are `stored`, as
/// many as `stored` has (see [`head_matches`]).
fn boundary_matches(path: &Path, file: &File, offset: u64, stored: &[u8]) -> Result<bool> {
    let len = stored.len() as u64;
    if stored.is_empty() || len > offset {
        return Ok(false);
    }
    let mut handle: &File = file;
    let mut boundary = vec![0; stored.len()];
    handle
        .seek(SeekFrom::Start(offset - len))
        .and_then(|_| handle.read_exact(&mut boundary))
        .with_context(|| format!("Failed to read events AHR file at {}", path.display()))?;
    Ok(boundary == stored)
}

/// The first [`TAIL_HEAD_LEN`] bytes of `file` (`len` bytes long), at `path`.
fn read_head(path: &Path, file: &File, len: u64) -> Result<Vec<u8>> {
    let mut handle: &File = file;
    let mut head = vec![0; len.min(TAIL_HEAD_LEN as u64) as usize];
    handle
        .seek(SeekFrom::Start(0))
        .and_then(|_| handle.read_exact(&mut head))
        .with_context(|| format!("Failed to read events AHR file at {}", path.display()))?;
    Ok(head)
}

/// The [`TAIL_HEAD_LEN`] bytes of `file` before `offset` (fewer when `offset`
/// is closer to the start), at `path`.
fn read_boundary(path: &Path, file: &File, offset: u64) -> Result<Vec<u8>> {
    let len = offset.min(TAIL_HEAD_LEN as u64);
    let mut handle: &File = file;
    let mut boundary = vec![0; len as usize];
    handle
        .seek(SeekFrom::Start(offset - len))
        .and_then(|_| handle.read_exact(&mut boundary))
        .with_context(|| format!("Failed to read events AHR file at {}", path.display()))?;
    Ok(boundary)
}

/// A reader counting the bytes read through it, for
/// [`SessionEventsTail::read_new`] to know where each block ends.
struct CountingReader<R> {
    inner: R,
    consumed: Rc<Cell<u64>>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.consumed.set(self.consumed.get() + read as u64);
        Ok(read)
    }
}

/// Visit only session-info [`SessionEvent`] records in an AHR events file,
/// and the session's `error` events.
///
/// Session list/status surfaces only need lifecycle and orchestration metadata.
/// Filtering by the binary event-kind tag before JSON deserialization avoids
/// replaying large tool/log payloads when a directory contains many historic
/// recordings. Full event replay should continue using [`visit_session_events`].
///
/// An `error` event is tagged as an agent message, among the payloads the tag
/// filter exists to skip, but it is what a listed session's `failure_reason`
/// comes from (`specs/REST-Service/API.md` § "List Sessions"), and a session
/// has few of them. So an agent-message payload is decoded when it begins as
/// an `error` event does ([`is_error_event_payload`]), and no other one is.
pub fn visit_session_info_events(
    events_ahr_path: &Path,
    mut visit: impl FnMut(SessionEvent),
) -> Result<usize> {
    if !events_ahr_path.exists() {
        debug!(
            path = %events_ahr_path.display(),
            "Events AHR file does not exist, returning empty session-info event list"
        );
        return Ok(0);
    }
    #[cfg(test)]
    session_info_decodes::observe(events_ahr_path);

    let mut reader = AhrReader::new(events_ahr_path).with_context(|| {
        format!(
            "Failed to open events AHR file at {}",
            events_ahr_path.display()
        )
    })?;

    let mut session_info_count = 0;
    let agent_event_count = reader
        .visit_agent_event_records(|_ts_ns, _event_idx, event_kind_tag, payload| {
            if !is_session_info_record(event_kind_tag, payload) {
                return Ok(());
            }
            match serde_json::from_slice::<SessionEvent>(payload) {
                Ok(event) => {
                    session_info_count += 1;
                    visit(event);
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        path = %events_ahr_path.display(),
                        "Failed to deserialize session-info SessionEvent from AHR payload, skipping"
                    );
                }
            }
            Ok(())
        })
        .with_context(|| {
            format!(
                "Failed to read session-info events from AHR file at {}",
                events_ahr_path.display()
            )
        })?;

    trace!(
        path = %events_ahr_path.display(),
        agent_event_count,
        session_info_count,
        "Visited session-info events from AHR"
    );

    Ok(agent_event_count)
}

/// [`visit_session_info_events`] over the records of one block, as
/// [`SessionEventsTail::read_new_blocks`] hands them: the session-info and
/// `error` events among them are visited, each with its AHR event index.
/// Returns the number of agent events in the block, of every kind.
pub fn visit_block_session_info_events(
    events_ahr_path: &Path,
    block_events: Vec<ah_recorder::ahr_events::AhrEvent>,
    mut visit: impl FnMut(u32, SessionEvent),
) -> usize {
    #[cfg(test)]
    session_info_decodes::observe(events_ahr_path);
    let mut agent_event_count = 0;
    for ahr_event in block_events {
        let ah_recorder::ahr_events::AhrEvent::AgentEvent {
            event_idx,
            event_kind_tag,
            payload,
            ..
        } = ahr_event
        else {
            continue;
        };
        agent_event_count += 1;
        if !is_session_info_record(event_kind_tag, &payload) {
            continue;
        }
        match serde_json::from_slice::<SessionEvent>(&payload) {
            Ok(event) => visit(event_idx, event),
            Err(e) => {
                warn!(
                    error = %e,
                    path = %events_ahr_path.display(),
                    "Failed to deserialize session-info SessionEvent from AHR payload, skipping"
                );
            }
        }
    }
    agent_event_count
}

/// One block's records for the recording-summary maintainer, which keeps both
/// a recording's summary and its session's wait-state row: each agent event
/// of the block is numbered with its ordinal among the agent events of the
/// whole file (`first_ordinal` for the block's first one), and these are
/// decoded and visited:
///
/// * the session-info and `error` events, with `summary = true`: what the
///   summary folds ([`visit_block_session_info_events`]);
/// * the `tool_use` and `user_input` events, with `summary = false`: they
///   release a wait whose recorder publishes no state
///   (`crate::inbox::WaitFold`), and the summary does not fold them. They are
///   picked out by their tag and the start of their payload, so tool results
///   and other tool records are not decoded.
///
/// The ordinal, not the record's `event_idx`, is the wait state's recording
/// position (`crate::wait_state::Stream::Recording`): every writer of the
/// file appends under its events lock, so file order is the one order of the
/// session's events, while `event_idx` is chosen by each writer and can
/// repeat (a REST push numbers it from its in-memory event list). Returns
/// the number of agent events in the block, of every kind.
pub fn visit_block_summary_and_wait_events(
    events_ahr_path: &Path,
    block_events: Vec<ah_recorder::ahr_events::AhrEvent>,
    first_ordinal: u64,
    mut visit: impl FnMut(u64, SessionEvent, bool, bool),
) -> usize {
    #[cfg(test)]
    session_info_decodes::observe(events_ahr_path);
    let mut agent_event_count = 0;
    for ahr_event in block_events {
        let ah_recorder::ahr_events::AhrEvent::AgentEvent {
            event_kind_tag,
            payload,
            ..
        } = ahr_event
        else {
            continue;
        };
        let ordinal =
            first_ordinal.saturating_add(u64::try_from(agent_event_count).unwrap_or(u64::MAX));
        agent_event_count += 1;
        let summary = is_session_info_record(event_kind_tag, &payload);
        if !summary && !is_wait_release_record(event_kind_tag, &payload) {
            continue;
        }
        // A delivery's record carries the journal's reserved fields
        // ([`delivery_event_payload`]): its place in the file is where the
        // journal projected it, not where the session's order puts it.
        let delivered = is_delivery_record(&payload);
        match serde_json::from_slice::<SessionEvent>(&payload) {
            Ok(event) => visit(ordinal, event, summary, delivered),
            Err(e) => {
                warn!(
                    error = %e,
                    path = %events_ahr_path.display(),
                    "Failed to deserialize a SessionEvent from AHR payload, skipping"
                );
            }
        }
    }
    agent_event_count
}

/// Whether an AHR record is a `tool_use` or `user_input` event, by its tag
/// and its payload's `type`, read without decoding the rest of the record (a
/// tool record can carry a large output).
///
/// A record the server writes from a `SessionEvent` starts with its `type`:
/// the event is internally tagged and its derived serialization writes the
/// tag first. A delivery's record does not always: its payload goes through
/// a `serde_json::Value` to gain the two reserved `_ah_delivery_*` fields
/// ([`delivery_event_payload`]), and a `Value` object keeps its keys in
/// insertion order only when `serde_json`'s `preserve_order` feature reaches
/// this build through some other crate; without it the keys are sorted and
/// `_ah_delivery_event_index` comes first. Such a record is recognised by that
/// prefix and its `type` read alone, so the release rule does not depend on a
/// feature another crate happens to enable (review of milestone M16, finding
/// 8).
fn is_wait_release_record(event_kind_tag: u8, payload: &[u8]) -> bool {
    use ah_recorder::format::{EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE};
    let expected = match event_kind_tag {
        EVENT_TAG_TOOL_EXECUTION => "tool_use",
        EVENT_TAG_USER_MESSAGE => "user_input",
        _ => return false,
    };
    let tagged_first = format!(r#"{{"type":"{expected}","#);
    if payload.starts_with(tagged_first.as_bytes()) {
        return true;
    }
    payload.starts_with(format!(r#"{{"{DELIVERY_EVENT_INDEX_FIELD}""#).as_bytes())
        && payload_type(payload).as_deref() == Some(expected)
}

/// The top-level `type` of a JSON object payload, every other field skipped
/// unread; `None` when the payload is no such object.
fn payload_type(payload: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct TypeOnly {
        #[serde(rename = "type")]
        kind: String,
    }
    serde_json::from_slice::<TypeOnly>(payload).ok().map(|tagged| tagged.kind)
}

/// What tests observe of the session-info decoders, per recording: how many
/// times one was decoded (a whole file by [`visit_session_info_events`], or a
/// block by [`visit_block_session_info_events`]), and a hook run as each
/// decode starts, on the thread that decodes.
#[cfg(test)]
pub(crate) mod session_info_decodes {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, LazyLock, Mutex};

    type Hook = Arc<dyn Fn() + Send + Sync>;

    static DECODES: LazyLock<Mutex<HashMap<PathBuf, usize>>> = LazyLock::new(Default::default);
    static HOOKS: LazyLock<Mutex<HashMap<PathBuf, Hook>>> = LazyLock::new(Default::default);

    /// How many times the recording at `path` was decoded.
    pub(crate) fn count(path: &Path) -> usize {
        DECODES
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    /// Run `hook` as each decode of the recording at `path` starts.
    pub(crate) fn on_decode(path: &Path, hook: impl Fn() + Send + Sync + 'static) {
        HOOKS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(path.to_path_buf(), Arc::new(hook));
    }

    pub(super) fn observe(path: &Path) {
        *DECODES
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(path.to_path_buf())
            .or_default() += 1;
        let hook = HOOKS.lock().unwrap_or_else(|p| p.into_inner()).get(path).cloned();
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// Whether an agent-event record is one [`visit_session_info_events`] decodes.
fn is_session_info_record(event_kind_tag: u8, payload: &[u8]) -> bool {
    event_kind_tag == EVENT_TAG_SESSION_INFO
        || (event_kind_tag == EVENT_TAG_AGENT_MESSAGE && is_error_event_payload(payload))
}

/// Whether an AHR payload is, by its first bytes, a JSON `SessionEvent::Error`.
///
/// `SessionEvent` is internally tagged (`#[serde(tag = "type")]`), and serde
/// writes the tag before the variant's fields, so every payload a writer
/// serialized from an `error` event starts with exactly this prefix. A cheap
/// pre-filter, not a decoder: the payload is still deserialized afterwards.
fn is_error_event_payload(payload: &[u8]) -> bool {
    payload.starts_with(br#"{"type":"error","#)
}

/// Count all agent-event records in an AHR events file without decoding their
/// JSON payloads.
///
/// Resume cursors and index acknowledgements only need the durable event count;
/// replaying every payload here makes daemon startup and reconnect paths scale
/// with historic tool/log payload volume.
/// One more than the highest AHR event index in `events_ahr_path` from byte
/// `offset` on, or `next` when that is larger. `offset` must be a block
/// boundary.
fn next_event_index_after(events_ahr_path: &Path, offset: u64, next: u32) -> Result<u32> {
    let mut file = File::open(events_ahr_path)
        .with_context(|| format!("opening {}", events_ahr_path.display()))?;
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("seeking {} to {offset}", events_ahr_path.display()))?;
    let mut reader = AhrReader::from_reader(BufReader::new(file));
    let mut maximum = None::<u32>;
    reader
        .visit_agent_event_records(|_timestamp, event_idx, _tag, _payload| {
            maximum = Some(maximum.map_or(event_idx, |current| current.max(event_idx)));
            Ok(())
        })
        .with_context(|| {
            format!(
                "scanning AHR event indexes of {} from {offset}",
                events_ahr_path.display()
            )
        })?;
    match maximum {
        None => Ok(next),
        Some(maximum) => maximum.checked_add(1).map(|after| after.max(next)).ok_or_else(|| {
            anyhow::anyhow!(
                "AHR event index space exhausted in {}",
                events_ahr_path.display()
            )
        }),
    }
}

/// What [`read_session_events_after`] read (HHP-M6).
#[derive(Debug, Default)]
pub struct EventsAfter {
    /// The session events whose record index is above the cursor, in file
    /// order, with their index: at most the limit asked for.
    pub events: Vec<(u32, SessionEvent)>,
    /// How many session-event records were decoded to find them: the cost
    /// of the read, whatever it returns.
    pub decoded: usize,
    /// Whether events above the cursor follow the last one returned.
    pub more: bool,
    /// Where decoding started: a checkpoint's offset, or 0.
    pub start: u64,
}

/// The session events of `events_ahr_path` whose record `event_idx` is above
/// `after` (all of them for `None`), at most `limit`, decoded from the block
/// at `start` (a checkpoint's offset,
/// [`ah_local_db::RecordingEventCheckpoints::before`], or 0).
///
/// Records are read in file order. The hub's own mirrored events can carry
/// an index at or below a producer's events before them (they take the
/// hub's count); those at or below `after` are skipped like any other. A
/// block still being written ends the read. A missing file has no events.
///
/// Blocking: decoding is proportional to the bytes from `start` to the
/// last event returned.
pub fn read_session_events_after(
    events_ahr_path: &Path,
    start: u64,
    after: Option<u32>,
    limit: usize,
) -> Result<EventsAfter> {
    let mut read = EventsAfter {
        start,
        ..EventsAfter::default()
    };
    let mut file = match File::open(events_ahr_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(read),
        Err(error) => {
            return Err(
                anyhow::Error::new(error).context(format!("opening {}", events_ahr_path.display()))
            );
        }
    };
    let len = file
        .metadata()
        .with_context(|| format!("statting {}", events_ahr_path.display()))?
        .len();
    file.seek(SeekFrom::Start(start))
        .with_context(|| format!("seeking {} to {start}", events_ahr_path.display()))?;
    let consumed = Rc::new(Cell::new(0));
    let mut reader = AhrReader::from_reader(CountingReader {
        inner: BufReader::new(file),
        consumed: Rc::clone(&consumed),
    });
    loop {
        let block_events = match reader.read_next_block() {
            Ok(Some(block_events)) => block_events,
            Ok(None) => break,
            Err(error)
                if error.kind() == std::io::ErrorKind::UnexpectedEof
                    && start + consumed.get() >= len =>
            {
                break;
            }
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "reading {} from {start}",
                    events_ahr_path.display()
                )));
            }
        };
        let mut full = false;
        let events = &mut read.events;
        let decoded =
            visit_block_session_events(events_ahr_path, block_events, &mut |event_idx, event| {
                if after.is_some_and(|after| event_idx <= after) {
                    return;
                }
                if events.len() < limit {
                    events.push((event_idx, event));
                } else {
                    full = true;
                }
            });
        read.decoded += decoded;
        if full {
            read.more = true;
            break;
        }
    }
    Ok(read)
}

/// [`read_session_events_after`] for `session_id`'s recording under
/// `recordings_dir`, from the checkpoint before `after` that the
/// recording-summary maintainer stored for the file as it is now
/// (`ah_local_db::RecordingEventCheckpoints`), looked up on the read pool.
/// Without one, or when the read from it fails (a file rewritten in place
/// since it was folded), the recording is read from its start. Runs the
/// decoding on the blocking pool.
pub async fn session_events_after(
    db: &ah_local_db::Database,
    recordings_dir: &Path,
    session_id: &str,
    after: Option<u32>,
    limit: usize,
) -> Result<EventsAfter> {
    let path = events_ahr_path(recordings_dir, session_id);
    let start = match after {
        None => 0,
        Some(after) => {
            let identity = {
                let path = path.clone();
                tokio::task::spawn_blocking(move || file_identity_key(&path)).await?
            };
            match identity {
                Ok(identity) => ah_local_db::RecordingEventCheckpoints::before(
                    db.read_pool(),
                    session_id,
                    &identity,
                    i64::from(after),
                )
                .await
                .map_or_else(
                    |error| {
                        debug!(session_id, error = %error, "no recording checkpoint read");
                        0
                    },
                    |checkpoint| checkpoint.map_or(0, |checkpoint| checkpoint.block_off),
                ),
                Err(_) => 0,
            }
        }
    };
    tokio::task::spawn_blocking(move || {
        match read_session_events_after(&path, start, after, limit) {
            Err(error) if start > 0 => {
                debug!(
                    path = %path.display(),
                    start,
                    error = %error,
                    "reading a recording from its checkpoint failed; reading it from its start"
                );
                read_session_events_after(&path, 0, after, limit)
            }
            read => read,
        }
    })
    .await?
}

/// The fixture of the producer-topic catch-up tests (HHP-M6, condition (A)
/// of the lead's review): a direct session's recording and store rows as
/// the hub writes them, and the answer today's whole read gives.
#[cfg(test)]
pub(crate) mod catch_up_fixture {
    use super::*;
    use crate::active_session::EventId;

    /// How [`producer_session`] builds the session.
    pub(crate) struct Options {
        /// Uploads, numbered `0..uploads` by the producer.
        pub uploads: u32,
        /// After which upload each hub event happens (non-decreasing); hub
        /// event `i` gets store seq `i + 1` and anchor `p` = that upload.
        pub hub_after: Vec<u32>,
        /// Uploads per recording block (each batch an upload flushes).
        pub per_block: u32,
        /// `Some((hub event, upload))`: that hub event's mirror is written
        /// late, after the given upload, though its row is anchored at its
        /// own `p` (the edge case of test (2)).
        pub late_mirror: Option<(usize, u32)>,
        /// Fold the recording, so its checkpoints exist (test (3) does not).
        pub fold: bool,
        /// Whether a mirror's `event_idx` (the hub's in-memory list length)
        /// counts the uploads too: `true` when that list was reseeded from a
        /// merged history (the idx then collides with upload numbers),
        /// `false` for the hub's own events only (a small idx, below `p`).
        pub mirrors_count_uploads: bool,
    }

    impl Default for Options {
        fn default() -> Self {
            Self {
                uploads: 10_000,
                hub_after: (0..10).map(|i| 999 + i * 1_000).collect(),
                per_block: 25,
                late_mirror: None,
                fold: true,
                mirrors_count_uploads: true,
            }
        }
    }

    /// A direct session written as the hub writes one.
    pub(crate) struct ProducerSession {
        pub db: ah_local_db::Database,
        pub dir: tempfile::TempDir,
        pub session_id: String,
        /// Each hub event's id, `p.k`, in store order.
        pub hub_events: Vec<EventId>,
        pub registry: AhrEventWriterRegistry,
    }

    fn upload(index: u32) -> SessionEvent {
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("upload {index}"),
            None,
            u64::from(index),
        )
    }

    fn hub_event(index: usize) -> SessionEvent {
        SessionEvent::status(
            ah_rest_api_contract::SessionStatus::Running,
            1_000_000 + index as u64,
        )
    }

    /// Write the session: uploads as producer records (`event_idx` = the
    /// producer's number), each hub event as its store row (seq `k`, its
    /// anchor `p` in the payload) and its mirror in the recording at the
    /// hub's own count (the in-memory list's length: every event so far),
    /// then fold the recording when asked.
    pub(crate) async fn producer_session(options: Options) -> ProducerSession {
        let dir = tempfile::tempdir().expect("dir");
        let db = ah_local_db::Database::open_in_memory().await.expect("database");
        let registry = AhrEventWriterRegistry::new(
            dir.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let session_id = "direct-catch-up".to_string();
        let store = ah_local_db::SessionEventStore::new(db.pool());
        let mut hub_events = Vec::new();
        let mut late: Option<SessionEvent> = None;
        let mut hub_count = 0_u32;
        let mut next_hub = 0_usize;
        let mirror_idx = |upload: u32, hubs_before: u32| {
            if options.mirrors_count_uploads {
                upload + 1 + hubs_before
            } else {
                hubs_before
            }
        };
        for index in 0..options.uploads {
            let (written, failed) = registry.write_raw_records(
                &session_id,
                vec![session_event_to_record(&upload(index), index, &session_id)],
            );
            assert!(written == 1 && failed.is_none(), "upload {index}: {failed:?}");
            while options.hub_after.get(next_hub) == Some(&index) {
                let event = hub_event(next_hub);
                let (kind, payload) =
                    crate::models::durable_session_event_kind(&event).expect("kind");
                let payload = crate::models::with_stream_anchor(payload, u64::from(index));
                let seq = store
                    .append(&session_id, &kind, Some(&payload))
                    .await
                    .expect("store row");
                hub_events.push(EventId::new(
                    u64::from(index),
                    u32::try_from(seq).expect("seq"),
                ));
                if options.late_mirror.map(|(hub, _)| hub) == Some(next_hub) {
                    late = Some(event);
                } else {
                    registry
                        .write_event(&session_id, &event, mirror_idx(index, hub_count))
                        .expect("mirror");
                }
                hub_count += 1;
                next_hub += 1;
            }
            if let (Some((_, after)), true) = (options.late_mirror, late.is_some()) {
                if after == index {
                    let event = late.take().expect("late mirror");
                    registry
                        .write_event(&session_id, &event, mirror_idx(index, hub_count))
                        .expect("late mirror");
                }
            }
            if index % options.per_block == options.per_block - 1 {
                registry.flush_session(&session_id);
            }
        }
        registry.flush_session(&session_id);
        assert!(
            late.is_none(),
            "the late mirror's upload must come after its hub event's own upload"
        );
        let session = ProducerSession {
            db,
            dir,
            session_id,
            hub_events,
            registry,
        };
        if options.fold {
            session.fold().await;
        }
        session
    }

    impl ProducerSession {
        /// The session's `events.ahr`.
        pub(crate) fn path(&self) -> PathBuf {
            events_ahr_path(self.dir.path(), &self.session_id)
        }

        /// Write upload `index` now, as the producer's next upload does (a
        /// later upload after the catch-up's read), in a block of its own.
        pub(crate) fn append_upload(&self, index: u32) {
            let (written, failed) = self.registry.write_raw_records(
                &self.session_id,
                vec![session_event_to_record(&upload(index), index, &self.session_id)],
            );
            assert!(written == 1 && failed.is_none(), "upload {index}: {failed:?}");
            self.registry.flush_session(&self.session_id);
        }

        /// Fold the recording (summary, wait state, checkpoints).
        pub(crate) async fn fold(&self) {
            let maintainer = Arc::new(crate::recording_summaries::RecordingSummaryMaintainer::new(
                self.db.pool().clone(),
                self.dir.path().to_path_buf(),
                tokio::runtime::Handle::current(),
                None,
            ));
            maintainer.notify(&self.session_id);
            maintainer.settle().await;
        }

        /// What today's whole read gives after `after`: every store row and
        /// every record of the recording, merged by
        /// [`crate::handlers::topic_event_stream::assemble_producer_history`],
        /// in topic order.
        pub(crate) async fn whole_answer(&self, after: EventId) -> Vec<(EventId, SessionEvent)> {
            let rows = ah_local_db::SessionEventStore::new(self.db.pool())
                .read_after(&self.session_id, 0)
                .await
                .expect("store rows")
                .into_iter()
                .filter_map(|row| Some((u64::try_from(row.seq).ok()?, row.payload?)))
                .collect();
            let mut recorded = Vec::new();
            visit_indexed_session_events(&self.path(), |index, event| {
                recorded.push((index, event));
            })
            .expect("recording");
            crate::handlers::topic_event_stream::assemble_producer_history(rows, recorded)
                .into_iter()
                .filter(|(id, _)| *id > after)
                .collect()
        }
    }

    /// The fixture writes what it says: the whole answer holds every upload
    /// and every hub event with its `p.k`, in order; the fold stored
    /// checkpoints; and the reader, from the checkpoint before a late
    /// cursor, finds the uploads the whole answer has after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_producer_fixture_writes_a_direct_session_as_the_hub_does() {
        let session = producer_session(Options::default()).await;
        let all = session.whole_answer(EventId::default()).await;
        let hub: Vec<EventId> = all
            .iter()
            .filter(|(id, _)| id.sub > 0)
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(hub, session.hub_events, "every hub event once, as p.k");
        assert_eq!(all.len(), 10_000 - 1 + 10, "uploads after 0, and the hub events");
        assert!(all.windows(2).all(|pair| pair[0].0 < pair[1].0), "topic order");
        assert!(
            !ah_local_db::RecordingEventCheckpoints::all(session.db.pool(), &session.session_id)
                .await
                .expect("checkpoints")
                .is_empty()
        );
        let cursor = EventId::new(9_900, 0);
        let read = session_events_after(
            &session.db,
            session.dir.path(),
            &session.session_id,
            Some(9_900),
            usize::MAX,
        )
        .await
        .expect("read");
        // ~100 records after the cursor, a checkpoint interval (64), a block
        // (25), and the few the mirrors' higher indexes add to the running max.
        assert!(read.start > 0 && read.decoded <= 250, "from a checkpoint: {read:?}");
        let uploads_after: Vec<u32> = session
            .whole_answer(cursor)
            .await
            .iter()
            .filter(|(id, _)| id.sub == 0)
            .map(|(id, _)| u32::try_from(id.seq).expect("idx"))
            .collect();
        let read_uploads: Vec<u32> = read
            .events
            .iter()
            .map(|(index, _)| *index)
            .filter(|index| uploads_after.contains(index))
            .collect();
        assert_eq!(read_uploads, uploads_after);

        // A later upload lands after everything, in the whole answer too.
        session.append_upload(10_000);
        let last = session.whole_answer(cursor).await.last().map(|(id, _)| *id);
        assert_eq!(last, Some(EventId::from(10_000_u64)));
    }

    /// The edge case is written as described: the late mirror lands after the
    /// given upload, and the whole answer still has its hub event once, at
    /// its own `p.k`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_late_mirror_lands_after_its_upload_and_keeps_its_id() {
        let session = producer_session(Options {
            uploads: 400,
            hub_after: vec![99, 199, 299],
            late_mirror: Some((1, 350)),
            ..Options::default()
        })
        .await;
        let all = session.whole_answer(EventId::default()).await;
        let hub: Vec<EventId> = all
            .iter()
            .filter(|(id, _)| id.sub > 0)
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(hub, session.hub_events);
        let mut positions = Vec::new();
        visit_indexed_session_events(&session.path(), |index, event| {
            positions.push((index, event));
        })
        .expect("recording");
        let late = positions
            .iter()
            .position(|(_, event)| *event == hub_event(1))
            .expect("the late mirror is recorded");
        let upload_350 = positions
            .iter()
            .position(|(_, event)| *event == upload(350))
            .expect("upload 350");
        assert!(late > upload_350, "written after upload 350");
    }
}

pub fn count_agent_events(events_ahr_path: &Path) -> Result<usize> {
    if !events_ahr_path.exists() {
        debug!(
            path = %events_ahr_path.display(),
            "Events AHR file does not exist, returning zero agent-event count"
        );
        return Ok(0);
    }

    let mut reader = AhrReader::new(events_ahr_path).with_context(|| {
        format!(
            "Failed to open events AHR file at {}",
            events_ahr_path.display()
        )
    })?;

    let count = reader
        .visit_agent_event_records(|_ts_ns, _event_idx, _event_kind_tag, _payload| Ok(()))
        .with_context(|| {
            format!(
                "Failed to count agent events from AHR file at {}",
                events_ahr_path.display()
            )
        })?;

    trace!(
        path = %events_ahr_path.display(),
        agent_event_count = count,
        "Counted agent events from AHR"
    );

    Ok(count)
}

/// Build the path to a session's events AHR file.
///
/// `session_id` must be a single safe path component (see
/// [`is_safe_session_id_component`]). If the caller passes anything that
/// could escape `recordings_dir` (absolute path, `..`, embedded
/// separators, NUL), this function redirects the path to a reserved
/// `__invalid_session_id__` placeholder under `recordings_dir` rather
/// than returning the attacker-controlled escape path. Callers are still
/// expected to reject invalid session_ids upstream (see
/// [`is_safe_session_id_component`]); this is defense in depth.
pub fn events_ahr_path(recordings_dir: &Path, session_id: &str) -> PathBuf {
    if is_safe_session_id_component(session_id) {
        recordings_dir.join(session_id).join("events.ahr")
    } else {
        recordings_dir.join("__invalid_session_id__").join("events.ahr")
    }
}

/// Validate that `session_id` is a single safe path component when joined
/// onto `recordings_dir`. Rejects empty strings, embedded path separators
/// (`/`, `\\`), NUL bytes, and the special `.` / `..` traversal tokens.
///
/// This is intentionally stricter than POSIX requires — production
/// session ids are UUIDs (see `create_session` in `handlers::sessions`)
/// or `mux:<window>:<pane>` identifiers, neither of which carries a
/// path separator. Anything else arriving at a path-construction site
/// is either a bug or an attempt to escape `recordings_dir`.
pub fn is_safe_session_id_component(session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    if session_id == "." || session_id == ".." {
        return false;
    }
    for c in session_id.chars() {
        if c == '/' || c == '\\' || c == '\0' {
            return false;
        }
    }
    // Belt-and-braces: ensure the OS sees this as a single Normal
    // component. PathBuf treats a leading "/" as a root component, a
    // leading drive prefix as Prefix, etc. — by walking components we
    // catch any platform-specific oddity that the char scan above
    // missed.
    let mut iter = Path::new(session_id).components();
    let first = iter.next();
    if iter.next().is_some() {
        return false;
    }
    matches!(first, Some(std::path::Component::Normal(_)))
}

#[cfg(test)]
mod tests {

    /// M16 review finding 8: a delivered `user_input` record is a release
    /// record whatever order its payload's keys come in. Without
    /// `serde_json/preserve_order` the delivery's reserved fields sort before
    /// `type`; the record must still be recognised, and a record of another
    /// type with the same prefix must not.
    #[test]
    fn a_delivered_release_record_is_recognised_whatever_its_key_order() {
        use ah_recorder::format::{EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE};
        let sorted = br#"{"_ah_delivery_event_index":0,"_ah_delivery_operation_id":"op-1","content":"go on","type":"user_input"}"#;
        assert!(super::is_wait_release_record(
            EVENT_TAG_USER_MESSAGE,
            sorted
        ));
        let tagged_first =
            br#"{"type":"user_input","content":"go on","_ah_delivery_event_index":0}"#;
        assert!(super::is_wait_release_record(
            EVENT_TAG_USER_MESSAGE,
            tagged_first
        ));
        let error = br#"{"_ah_delivery_event_index":0,"message":"x","type":"error"}"#;
        assert!(!super::is_wait_release_record(
            EVENT_TAG_USER_MESSAGE,
            error
        ));
        let tool = br#"{"_ah_delivery_event_index":3,"output":"...","type":"tool_use"}"#;
        assert!(super::is_wait_release_record(
            EVENT_TAG_TOOL_EXECUTION,
            tool
        ));
        assert!(!super::is_wait_release_record(
            EVENT_TAG_TOOL_EXECUTION,
            sorted
        ));
    }
    use std::io::Write;

    use super::*;
    use ah_recorder::format::{
        EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE,
    };
    use ah_rest_api_contract::{SessionEvent, SessionStatus};
    use tempfile::TempDir;

    struct FailureLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-ahr-events-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create AHR event test log");
            Self { path, file }
        }
    }

    impl Drop for FailureLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn strict_delivery_projection_is_idempotent_and_rejects_index_conflicts() {
        let mut log = FailureLog::new("strict-delivery-idempotence");
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let original = SessionEvent::status(SessionStatus::Running, 10);
        let first = registry.write_event_once("strict-session", &original, 7);
        let replay = registry.write_event_once("strict-session", &original, 7);
        let conflict = registry.write_event_once(
            "strict-session",
            &SessionEvent::status(SessionStatus::Failed, 11),
            7,
        );
        let path = events_ahr_path(tmp.path(), "strict-session");
        let count = count_agent_events(&path);
        let _ = writeln!(
            log.file,
            "first={first:?} replay={replay:?} conflict={conflict:?} count={count:?}"
        );

        assert!(first.expect("first strict append"));
        assert!(!replay.expect("idempotent strict replay"));
        assert!(
            conflict
                .as_ref()
                .is_err_and(|error| error.to_string().contains("different data")),
            "same index with a different event must fail: {conflict:?}"
        );
        assert_eq!(count.expect("count strict AHR events"), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn strict_delivery_projection_serializes_independent_registries() {
        let mut log = FailureLog::new("strict-delivery-cross-registry-lock");
        let tmp = TempDir::new().expect("create cross-registry AHR tempdir");
        let first_registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let held_lock = first_registry
            .lock_session_events("shared-session")
            .expect("hold first registry's session lock");
        let second_registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let event = SessionEvent::status(SessionStatus::Running, 10);
        let thread_event = event.clone();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let result = second_registry.write_delivery_event_once(
                "shared-session",
                &thread_event,
                "shared-operation",
                0,
                0,
            );
            result_tx.send(result).expect("report blocked writer result");
        });

        let blocked = matches!(
            result_rx.recv_timeout(std::time::Duration::from_millis(150)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        drop(held_lock);
        let first = result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("independent registry should resume after lock release");
        writer.join().expect("join independent registry writer");
        let replay = first_registry.write_delivery_event_once(
            "shared-session",
            &event,
            "shared-operation",
            0,
            0,
        );
        let path = events_ahr_path(tmp.path(), "shared-session");
        let count = count_agent_events(&path);
        let _ = writeln!(
            log.file,
            "blocked={blocked} first={first:?} replay={replay:?} count={count:?}"
        );

        assert!(
            blocked,
            "independent AHR registries must share the file lock"
        );
        assert_eq!(first.expect("first cross-registry projection"), (true, 0));
        assert_eq!(
            replay.expect("cross-registry idempotent replay"),
            (false, 0)
        );
        assert_eq!(count.expect("count cross-registry AHR events"), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn strict_delivery_projection_rejects_preexisting_duplicate_index() {
        let mut log = FailureLog::new("strict-delivery-duplicate-index");
        let tmp = TempDir::new().expect("create duplicate-index tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let event = SessionEvent::status(SessionStatus::Running, 10);
        registry
            .write_event("duplicate-session", &event, 4)
            .expect("append first duplicate fixture");
        registry
            .write_event("duplicate-session", &event, 4)
            .expect("append second duplicate fixture");
        let result = registry.write_event_once("duplicate-session", &event, 4);
        let path = events_ahr_path(tmp.path(), "duplicate-session");
        let count = count_agent_events(&path);
        let _ = writeln!(log.file, "result={result:?} count={count:?}");

        assert!(
            result.as_ref().is_err_and(|error| error.to_string().contains("occurs 2 times")),
            "strict recovery must quarantine an already-duplicated cursor: {result:?}"
        );
        assert_eq!(count.expect("count duplicate fixture records"), 2);
    }

    /// A recorder-attached session's events.ahr is written by the recording
    /// aggregator (AHR-only indices) and the REST store projects deliveries
    /// into the same file under the indexed policy. Observed 2026-10-07: the
    /// projection found the recorder's event at its SQL index, refused, and
    /// recovery retried every 5 s forever. The projection must land once, at
    /// the next free index, and replay idempotently.
    #[test]
    #[serial_test::parallel(env)]
    fn indexed_delivery_projection_into_a_recorder_owned_file_lands_once() {
        let mut log = FailureLog::new("indexed-delivery-into-recorder-file");
        let tmp = TempDir::new().expect("tempdir");
        let recorder =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        for (idx, ts) in [(0, 10), (1, 11)] {
            recorder
                .write_event(
                    "recorded",
                    &SessionEvent::status(SessionStatus::Running, ts),
                    idx,
                )
                .expect("recorder event");
        }
        recorder.flush_session("recorded");
        let rest = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let delivered =
            SessionEvent::user_input("edit greet.py".to_string(), "text", None, None, 12);

        let first = rest.write_delivery_event_once("recorded", &delivered, "op-1", 0, 0);
        let replay = rest.write_delivery_event_once("recorded", &delivered, "op-1", 0, 0);
        let _ = writeln!(log.file, "first={first:?} replay={replay:?}");

        assert_eq!(first.expect("projection lands"), (true, 2));
        assert_eq!(replay.expect("replay is idempotent"), (false, 2));
    }

    /// The AHR event indexes of `path`, in file order.
    fn agent_event_indexes(path: &Path) -> Vec<u32> {
        let mut reader = AhrReader::new(path).expect("open events.ahr");
        let mut indexes = Vec::new();
        reader
            .visit_agent_event_records(|_timestamp, event_idx, _tag, _payload| {
                indexes.push(event_idx);
                Ok(())
            })
            .expect("scan events.ahr");
        indexes
    }

    /// `append_event` allocates from the file, so the indexes another writer
    /// takes in it (the REST store's delivery records, through its own
    /// registry) are never given out again, a registry opened on an existing
    /// recording continues after it, and a re-import starts over at 0.
    #[test]
    #[serial_test::parallel(env)]
    fn appended_events_continue_after_every_other_writer_of_the_file() {
        let mut log = FailureLog::new("append-event-shared-file");
        let tmp = TempDir::new().expect("tempdir");
        let recorder =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let status = |ts| SessionEvent::status(SessionStatus::Running, ts);
        let mut allocated = Vec::new();
        for ts in 0..3 {
            allocated.push(recorder.append_event("shared", &status(ts)).expect("append"));
        }
        let rest = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let delivered = SessionEvent::user_input("third task".to_string(), "text", None, None, 9);
        let delivery = rest
            .write_delivery_event_once("shared", &delivered, "op-1", 0, 0)
            .expect("delivery");
        allocated.push(recorder.append_event("shared", &delivered).expect("echo"));
        let replay = rest
            .write_delivery_event_once("shared", &delivered, "op-1", 0, 0)
            .expect("delivery replay");
        let restarted =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        allocated.push(restarted.append_event("shared", &status(10)).expect("after restart"));
        let path = events_ahr_path(tmp.path(), "shared");
        let indexes = agent_event_indexes(&path);
        let _ = writeln!(
            log.file,
            "allocated={allocated:?} delivery={delivery:?} replay={replay:?} indexes={indexes:?}"
        );

        assert_eq!(
            delivery,
            (true, 3),
            "the delivery takes the next free index"
        );
        assert_eq!(replay, (false, 3), "the delivery replays idempotently");
        assert_eq!(
            allocated,
            [0, 1, 2, 4, 5].map(Some).to_vec(),
            "the recorder skips the delivery's index"
        );
        assert_eq!(indexes, (0..6).collect::<Vec<u32>>());

        restarted.truncate_session("shared").expect("truncate");
        assert_eq!(
            restarted.append_event("shared", &status(11)).expect("after re-import"),
            Some(0),
            "a re-imported recording starts over"
        );
    }

    /// The guard that remains: under the indexed policy, a different delivery
    /// already at the delivery's own index is a real disagreement.
    #[test]
    #[serial_test::parallel(env)]
    fn indexed_delivery_projection_refuses_an_index_held_by_another_delivery() {
        let tmp = TempDir::new().expect("tempdir");
        let rest = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let first = SessionEvent::user_input("one".to_string(), "text", None, None, 1);
        let second = SessionEvent::user_input("two".to_string(), "text", None, None, 2);
        rest.write_delivery_event_once("s", &first, "op-a", 0, 0).expect("first");
        let conflict = rest.write_delivery_event_once("s", &second, "op-b", 0, 0);
        assert!(
            conflict
                .as_ref()
                .is_err_and(|e| e.to_string().contains("outside delivery identity")),
            "{conflict:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ahr_only_delivery_projection_uses_stable_identity_after_index_collision() {
        let mut log = FailureLog::new("ahr-only-delivery-index-collision");
        let tmp = TempDir::new().expect("create AHR-only projection tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let ordinary = SessionEvent::status(SessionStatus::Running, 10);
        let delivered = SessionEvent::user_input("continue".to_string(), "text", None, None, 11);
        registry
            .write_event("ahr-only-delivery", &ordinary, 0)
            .expect("append ordinary AHR-only event");

        let first = registry.write_delivery_event_once(
            "ahr-only-delivery",
            &delivered,
            "stable-delivery-operation",
            0,
            0,
        );
        let replay = registry.write_delivery_event_once(
            "ahr-only-delivery",
            &delivered,
            "stable-delivery-operation",
            0,
            0,
        );
        let conflict = registry.write_delivery_event_once(
            "ahr-only-delivery",
            &SessionEvent::user_input("changed".to_string(), "text", None, None, 12),
            "stable-delivery-operation",
            0,
            0,
        );
        registry.flush_session("ahr-only-delivery");
        let reconstructed =
            reconstruct_session_events(&events_ahr_path(tmp.path(), "ahr-only-delivery"));
        let _ = writeln!(
            log.file,
            "first={first:?} replay={replay:?} conflict={conflict:?} reconstructed={reconstructed:?}"
        );

        assert_eq!(first.expect("first delivery projection"), (true, 1));
        assert_eq!(replay.expect("stable delivery replay"), (false, 1));
        assert!(
            conflict
                .as_ref()
                .is_err_and(|error| error.to_string().contains("contains different data")),
            "the stable projection identity must reject changed payload: {conflict:?}"
        );
        assert_eq!(
            reconstructed.expect("reconstruct enriched delivery event"),
            vec![ordinary, delivered],
            "reserved projection metadata must be transparent to AHR history readers"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_roundtrip_status_event() {
        let tmp = TempDir::new().unwrap();
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);

        let event = SessionEvent::status(SessionStatus::Running, 1234567890);
        registry.write_event("test-session", &event, 0).unwrap();

        // Finalize to flush
        registry.finalize_session("test-session");

        let path = events_ahr_path(tmp.path(), "test-session");
        let events = reconstruct_session_events(&path).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SessionEvent::Status(_)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_roundtrip_multiple_events() {
        let tmp = TempDir::new().unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );

        let events_in = [
            SessionEvent::status(SessionStatus::Queued, 1000),
            SessionEvent::status(SessionStatus::Running, 2000),
            SessionEvent::thought("Analyzing the code".into(), None, 3000),
            SessionEvent::tool_use(
                "bash".into(),
                "ls -la".into(),
                "exec-1".into(),
                ah_rest_api_contract::SessionToolStatus::Started,
                4000,
            ),
            SessionEvent::status(SessionStatus::Completed, 5000),
        ];

        for (idx, event) in events_in.iter().enumerate() {
            registry.write_event("multi-session", event, idx as u32).unwrap();
        }

        registry.finalize_session("multi-session");

        let path = events_ahr_path(tmp.path(), "multi-session");
        let events_out = reconstruct_session_events(&path).unwrap();
        assert_eq!(events_out.len(), events_in.len());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn count_agent_events_does_not_decode_payloads() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("events.ahr");
        let mut writer = AhrWriter::create(&path, WriterConfig::default()).unwrap();
        let invalid_payload = vec![b'['; 4096];

        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                0,
                EVENT_TAG_TOOL_EXECUTION,
                invalid_payload,
            )))
            .unwrap();
        let status = serde_json::to_vec(&SessionEvent::status(SessionStatus::Running, 1)).unwrap();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                1,
                EVENT_TAG_SESSION_INFO,
                status,
            )))
            .unwrap();
        writer.finalize().unwrap();

        assert_eq!(
            count_agent_events(&path).unwrap(),
            2,
            "count-only scans must include non-session agent records without JSON decoding"
        );
        let mut statuses = Vec::new();
        let count = visit_session_info_events(&path, |event| {
            if let SessionEvent::Status(status) = event {
                statuses.push(status.status);
            }
        })
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(statuses, vec![SessionStatus::Running]);
    }

    /// A listed session's `failure_reason` comes from its `error` events
    /// (`specs/REST-Service/API.md` § "List Sessions"), which are tagged as
    /// agent messages: the session-info visitor decodes them, and still no
    /// other agent message (an error-level log included).
    #[test]
    #[serial_test::parallel(env)]
    fn session_info_visitor_also_yields_error_events() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("events.ahr");
        let events = [
            SessionEvent::status(SessionStatus::Running, 1),
            SessionEvent::thought("thinking".into(), None, 2),
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Error,
                "stderr line".into(),
                None,
                3,
            ),
            SessionEvent::error("agent exited with status 1".into(), 4),
            SessionEvent::status(SessionStatus::Failed, 5),
        ];
        let mut writer = AhrWriter::create(&path, WriterConfig::default()).unwrap();
        for (index, event) in events.iter().enumerate() {
            writer
                .append_record(Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    index as u32,
                    session_event_kind_tag(event),
                    serde_json::to_vec(event).unwrap(),
                )))
                .unwrap();
        }
        writer.finalize().unwrap();

        let mut visited = Vec::new();
        let count = visit_session_info_events(&path, |event| visited.push(event)).unwrap();
        assert_eq!(count, events.len());
        assert_eq!(
            visited,
            vec![events[0].clone(), events[3].clone(), events[4].clone()],
            "the visitor yields lifecycle events and error events, and no other agent message"
        );
    }

    /// Fleet-Session-Archive.md §3: a re-import truncates an imported
    /// session's recording. A writer that another registry (another REST
    /// process sharing the recordings directory) cached still holds the
    /// removed file open; it must notice the replacement and write the next
    /// record into the new file, not into the unlinked inode.
    #[test]
    #[serial_test::parallel(env)]
    fn a_cached_writer_follows_a_truncation_by_another_registry() {
        let mut log = FailureLog::new("cached-writer-follows-truncation");
        let tmp = TempDir::new().expect("create AHR tempdir");
        let first = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let second = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let log_record = |event_idx: u32, message: &str| {
            let event = SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                message.to_string(),
                None,
                u64::from(event_idx),
            );
            session_event_to_record(&event, event_idx, "imported")
        };

        first
            .write_raw_record("imported", log_record(1, "old upload"))
            .expect("first registry caches its writer");
        second.truncate_session("imported").expect("truncate from the other registry");
        first
            .write_raw_record("imported", log_record(1, "new upload"))
            .expect("write after the truncation");

        let messages: Vec<String> =
            reconstruct_session_events(&events_ahr_path(tmp.path(), "imported"))
                .expect("read the recording")
                .into_iter()
                .filter_map(|event| match event {
                    SessionEvent::Log(log) => {
                        Some(String::from_utf8_lossy(&log.message).into_owned())
                    }
                    _ => None,
                })
                .collect();
        let _ = writeln!(log.file, "messages={messages:?}");
        assert_eq!(
            messages,
            vec!["new upload".to_string()],
            "the record after the truncation is in the new file"
        );
    }

    /// The descriptors this process holds open on an `events.ahr` under
    /// `root`, read from `/proc/self/fd`: the observable the fleet-hub leak
    /// was measured with (each cached writer keeps one open).
    #[cfg(target_os = "linux")]
    fn open_events_ahr_descriptors(root: &Path) -> usize {
        let root = root.canonicalize().expect("canonicalize the recordings root");
        std::fs::read_dir("/proc/self/fd")
            .expect("list /proc/self/fd")
            .flatten()
            .filter(|entry| {
                std::fs::read_link(entry.path()).is_ok_and(|target| {
                    target.starts_with(&root)
                        && target.file_name() == Some(std::ffi::OsStr::new("events.ahr"))
                })
            })
            .count()
    }

    fn log_messages(path: &Path) -> Vec<String> {
        reconstruct_session_events(path)
            .expect("read the recording")
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::Log(log) => Some(String::from_utf8_lossy(&log.message).into_owned()),
                _ => None,
            })
            .collect()
    }

    fn log_event(message: &str, ts: u64) -> SessionEvent {
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            message.to_string(),
            None,
            ts,
        )
    }

    /// Auto-Daemonization.md § "Event writer lifetime": the registry keeps
    /// at most `MAX_CACHED_WRITERS` writers open, so sessions that are never
    /// finalized (abandoned, or whose terminal status never arrived) cannot
    /// accumulate `events.ahr` descriptors until `RLIMIT_NOFILE`. Eviction
    /// loses no record, and an evicted session's next write reopens its file
    /// in append mode after what it already holds.
    #[test]
    #[serial_test::parallel(env)]
    fn the_writer_cache_is_bounded_and_eviction_loses_no_record() {
        let mut log = FailureLog::new("writer-cache-bounded");
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let sessions = MAX_CACHED_WRITERS * 3;
        for index in 0..sessions {
            let session_id = format!("abandoned-{index}");
            registry
                .write_event(&session_id, &log_event(&format!("first {index}"), 1), 0)
                .expect("write the first event");
        }
        let cached = registry.writers.lock().expect("registry lock").map.len();
        let _ = writeln!(log.file, "sessions={sessions} cached={cached}");
        assert!(
            cached <= MAX_CACHED_WRITERS,
            "{cached} writers cached for {sessions} sessions; the cap is {MAX_CACHED_WRITERS}"
        );
        #[cfg(target_os = "linux")]
        {
            let open = open_events_ahr_descriptors(tmp.path());
            let _ = writeln!(log.file, "open_events_ahr_descriptors={open}");
            assert!(
                open <= MAX_CACHED_WRITERS,
                "{open} events.ahr descriptors open for {sessions} sessions; the cap is \
                 {MAX_CACHED_WRITERS}"
            );
        }

        // The first session was evicted long ago: a later write reopens it and
        // appends after the record it already holds.
        registry
            .write_event("abandoned-0", &log_event("second 0", 2), 1)
            .expect("write to an evicted session");
        registry.finalize_session("abandoned-0");
        for index in 0..sessions {
            let session_id = format!("abandoned-{index}");
            let messages = log_messages(&events_ahr_path(tmp.path(), &session_id));
            let mut expected = vec![format!("first {index}")];
            if index == 0 {
                expected.push("second 0".to_string());
            }
            let _ = writeln!(log.file, "{session_id}: {messages:?}");
            assert_eq!(
                messages, expected,
                "{session_id} lost or duplicated a record"
            );
        }
    }

    /// Opening one session's writer does not hold up another session's
    /// write (Auto-Daemonization.md § "Event writer lifetime", "Reopened on
    /// demand"). A reopen reads the recording to recover its block tail,
    /// which takes minutes for a recording of hundreds of MB; on the fleet
    /// hub it ran under the registry's one mutex, so every other session's
    /// upload waited for it (2026-11-20). The open of `slow` is held just
    /// before it opens its file, standing in for that read, and a write to
    /// `other` must complete meanwhile. The deadline only detects a write
    /// that waits for the held open; it is not a latency bound.
    #[cfg(feature = "test-support")]
    #[test]
    #[serial_test::parallel(env)]
    fn opening_one_sessions_writer_does_not_hold_up_another_sessions_write() {
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry = Arc::new(AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::AhrOnly,
        ));
        let pause = registry.pause_next_writer_open("slow");
        let slow = std::thread::spawn({
            let registry = Arc::clone(&registry);
            move || registry.write_event("slow", &log_event("slow first", 1), 0)
        });
        assert!(
            pause.wait_held(std::time::Duration::from_secs(60)),
            "the slow open never started"
        );
        let (done, finished) = std::sync::mpsc::channel();
        let other = std::thread::spawn({
            let registry = Arc::clone(&registry);
            move || {
                let written = registry.write_event("other", &log_event("other first", 1), 0);
                let _ = done.send(());
                written
            }
        });
        let other_finished = finished.recv_timeout(std::time::Duration::from_secs(10)).is_ok();
        pause.release();
        slow.join().expect("slow writer").expect("slow write");
        other.join().expect("other writer").expect("other write");
        assert!(
            other_finished,
            "a write to another session waited for a writer being opened"
        );
        registry.finalize_session("slow");
        registry.finalize_session("other");
        assert_eq!(
            log_messages(&events_ahr_path(tmp.path(), "slow")),
            vec!["slow first".to_string()]
        );
        assert_eq!(
            log_messages(&events_ahr_path(tmp.path(), "other")),
            vec!["other first".to_string()]
        );
    }

    /// The blocks of the AHR file at `path`, counted by their headers.
    fn ahr_block_count(path: &Path) -> usize {
        let bytes = std::fs::read(path).expect("read the recording");
        let mut cursor = std::io::Cursor::new(&bytes[..]);
        let mut blocks = 0;
        while (cursor.position() as usize) < bytes.len() {
            let header = ah_recorder::format::AhrBlockHeader::read_from(&mut cursor)
                .expect("a block header");
            cursor.set_position(cursor.position() + u64::from(header.compressed_len));
            blocks += 1;
        }
        blocks
    }

    /// `append_writes_one_block_per_batch` (HHP-M5, audit row I7): an
    /// upload's batch of 50 records becomes one AHR block, not one Brotli
    /// block per record, and a reader decodes all 50 in order.
    #[test]
    #[serial_test::parallel(env)]
    fn append_writes_one_block_per_batch() {
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let expected: Vec<String> = (0..50).map(|index| format!("record {index}")).collect();
        let records = expected
            .iter()
            .enumerate()
            .map(|(index, message)| {
                session_event_to_record(
                    &log_event(message, index as u64 + 1),
                    index as u32,
                    "batch",
                )
            })
            .collect();
        let (written, failure) = registry.write_raw_records("batch", records);
        assert!(failure.is_none(), "{failure:?}");
        assert_eq!(written, 50);
        registry.finalize_session("batch");
        let path = events_ahr_path(tmp.path(), "batch");
        assert_eq!(ahr_block_count(&path), 1, "one block for the batch");
        assert_eq!(log_messages(&path), expected);
    }

    /// A topic's batch of events (HHP-M5, the I9 seam with HHP-M4): one AHR
    /// block, consecutive indexes after the ones already in the file, and
    /// the next single append continues after the batch.
    #[test]
    #[serial_test::parallel(env)]
    fn append_events_writes_a_batch_as_one_block_with_consecutive_indexes() {
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        assert_eq!(
            registry.append_event("topic", &log_event("first", 1)).expect("append"),
            Some(0)
        );
        let batch: Vec<SessionEvent> =
            (0..50).map(|index| log_event(&format!("batched {index}"), index + 2)).collect();
        assert_eq!(
            registry.append_events("topic", &batch).expect("batch"),
            Some(1..51)
        );
        assert_eq!(
            registry.append_event("topic", &log_event("last", 99)).expect("append"),
            Some(51)
        );
        assert_eq!(
            registry.append_events("topic", &[]).expect("empty"),
            Some(0..0)
        );
        registry.finalize_session("topic");
        let path = events_ahr_path(tmp.path(), "topic");
        assert_eq!(
            ahr_block_count(&path),
            3,
            "one block per call, the batch included"
        );
        let mut expected = vec!["first".to_string()];
        expected.extend((0..50).map(|index| format!("batched {index}")));
        expected.push("last".to_string());
        assert_eq!(log_messages(&path), expected);
    }

    /// `append_takes_no_registry_wide_lock_across_io` (HHP-M5, audit row
    /// I5): while one session's evicted writer is stuck closing (the hook
    /// holds it just before its flush and `fsync`, standing in for a slow
    /// disk), appends to 20 other sessions complete, within the append
    /// target (p99 <= 10 ms, HPA-AREQ2). Before HHP-M5 the eviction closed
    /// the writer under the registry's one mutex, so every append waited.
    #[cfg(feature = "test-support")]
    #[test]
    #[serial_test::parallel(env)]
    fn append_takes_no_registry_wide_lock_across_io() {
        let mut log = FailureLog::new("no-registry-lock-across-io");
        let tmp = TempDir::new().expect("create AHR tempdir");
        let others: Vec<String> = (1..=20).map(|index| format!("o{index}")).collect();
        let registry = Arc::new(
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly)
                .with_max_cached_writers(1 + others.len()),
        );
        let write = |registry: &AhrEventWriterRegistry, session_id: &str, message: &str| {
            let record = session_event_to_record(&log_event(message, 1), 0, session_id);
            let (written, failure) = registry.write_raw_records(session_id, vec![record]);
            assert!(
                failure.is_none() && written == 1,
                "{session_id}: {failure:?}"
            );
        };
        // `slow` first, so it is the least recently used when the cache is full.
        write(&registry, "slow", "slow 0");
        for session_id in &others {
            write(&registry, session_id, "warm");
        }

        let pause = registry.pause_next_writer_close("slow");
        let trigger = std::thread::spawn({
            let registry = Arc::clone(&registry);
            move || write(&registry, "trigger", "evicts slow")
        });
        assert!(
            pause.wait_held(std::time::Duration::from_secs(60)),
            "the eviction of slow never started closing it"
        );

        let (done, finished) = std::sync::mpsc::channel();
        let appender = std::thread::spawn({
            let registry = Arc::clone(&registry);
            let others = others.clone();
            move || {
                let mut latencies = Vec::new();
                for round in 0..5 {
                    for session_id in &others {
                        let started = std::time::Instant::now();
                        write(&registry, session_id, &format!("round {round}"));
                        latencies.push(started.elapsed());
                    }
                }
                let _ = done.send(());
                latencies
            }
        });
        let completed_while_held =
            finished.recv_timeout(std::time::Duration::from_secs(30)).is_ok();
        pause.release();
        trigger.join().expect("trigger writer");
        let mut latencies = appender.join().expect("appender");
        latencies.sort();
        let p99 = latencies[latencies.len() * 99 / 100 - 1];
        let _ = writeln!(log.file, "latencies: {latencies:?}; p99 {p99:?}");
        assert!(
            completed_while_held,
            "appends to other sessions waited for a writer being closed; log {}",
            log.path.display()
        );
        assert!(
            p99 <= std::time::Duration::from_millis(10),
            "append p99 {p99:?} over 10 ms while another writer closes; log {}",
            log.path.display()
        );
        assert_eq!(
            log_messages(&events_ahr_path(tmp.path(), "slow")),
            vec!["slow 0".to_string()],
            "the evicted writer's record survived its delayed close"
        );
    }

    /// Auto-Daemonization.md § "Event writer lifetime": finalizing a
    /// session closes its `events.ahr`, and an event that arrives afterwards
    /// (a post-completion status transition) still lands after the earlier
    /// records, in a file every reader decodes.
    #[test]
    #[serial_test::parallel(env)]
    fn finalize_closes_the_writer_and_a_later_write_appends() {
        let mut log = FailureLog::new("finalize-then-append");
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        registry
            .write_event("done", &log_event("before", 1), 0)
            .expect("write before finalize");
        registry.finalize_session("done");
        #[cfg(target_os = "linux")]
        assert_eq!(
            open_events_ahr_descriptors(tmp.path()),
            0,
            "a finalized session keeps no events.ahr descriptor"
        );
        registry
            .write_event("done", &log_event("after", 2), 1)
            .expect("write after finalize");
        registry.finalize_session("done");
        let messages = log_messages(&events_ahr_path(tmp.path(), "done"));
        let _ = writeln!(log.file, "messages={messages:?}");
        assert_eq!(messages, vec!["before".to_string(), "after".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_missing_file_returns_empty() {
        let path = PathBuf::from("/nonexistent/events.ahr");
        let events = reconstruct_session_events(&path).unwrap();
        assert!(events.is_empty());
    }

    /// Regression test for the path-traversal vulnerability where an
    /// attacker-controlled `session_id` arriving via the wire-protocol
    /// `RegisterSession` handshake (or any REST endpoint that joins
    /// `session_id` onto `recordings_dir`) could be used to write
    /// `events.ahr` files outside the configured recordings root.
    ///
    /// The fix is twofold:
    /// 1. `events_ahr_path` redirects unsafe IDs to a reserved
    ///    `__invalid_session_id__` placeholder under `recordings_dir`,
    ///    so even callers that forget to validate at the boundary
    ///    cannot escape.
    /// 2. `AhrEventWriterRegistry::get_or_create_writer` refuses unsafe
    ///    IDs outright, so no file is opened in append mode.
    #[test]
    #[serial_test::parallel(env)]
    fn events_ahr_path_blocks_traversal() {
        let tmp = TempDir::new().unwrap();
        let recordings = tmp.path();

        let attacks = [
            "../escape",
            "../../etc/passwd",
            "/etc/passwd",
            "..",
            ".",
            "",
            "a/b",
            "a\\b",
            "\0",
            "with\0null",
        ];

        for attack in attacks {
            let path = events_ahr_path(recordings, attack);
            assert!(
                path.starts_with(recordings),
                "session_id {:?} produced path {} which escapes recordings_dir {}",
                attack,
                path.display(),
                recordings.display()
            );
            // Belt-and-braces: even after textual prefix check, the
            // path must canonicalize (parent-dir-aware) inside the
            // recordings root. We approximate by walking the path and
            // ensuring no ParentDir component appears between the
            // root and the leaf — `events_ahr_path` should produce a
            // clean `<recordings_dir>/__invalid_session_id__/events.ahr`
            // for every attack.
            let suffix = path.strip_prefix(recordings).expect("starts_with checked above");
            for comp in suffix.components() {
                match comp {
                    std::path::Component::Normal(_) => {}
                    other => panic!(
                        "session_id {:?} produced suspicious component {:?} in path {}",
                        attack,
                        other,
                        path.display()
                    ),
                }
            }
        }
    }

    /// Regression: the writer registry must refuse to open an AHR file
    /// for an unsafe session_id. Combined with
    /// `events_ahr_path_blocks_traversal`, this proves the path
    /// traversal attack chain is closed at the writer boundary even
    /// when an upstream caller forgets to validate.
    #[test]
    #[serial_test::parallel(env)]
    fn registry_refuses_unsafe_session_id() {
        let tmp = TempDir::new().unwrap();
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);

        // Try to write an event under an attacker-controlled session_id
        // that would have escaped recordings_dir pre-fix. The internal
        // `get_or_create_writer` should bail; `write_event` swallows
        // the error (logging a warning) and returns Ok, so verify by
        // confirming no escape file was created.
        let attacks = ["../escape", "/abs/path", "..", "", "/tmp/elsewhere"];
        for attack in attacks {
            let event = SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 0);
            let _ = registry.write_event(attack, &event, 0);
        }

        // No file should appear in /tmp/elsewhere or similar — and the
        // recordings_dir itself should contain at most a single
        // `__invalid_session_id__` directory (created by
        // `events_ahr_path` if any read-side call ever lands there)
        // and no traversal-escaping siblings.
        let escape_candidate = PathBuf::from("/tmp/elsewhere/events.ahr");
        assert!(
            !escape_candidate.exists(),
            "writer registry must not create files outside recordings_dir"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn is_safe_session_id_component_classifies_inputs() {
        // Real-world session ids — UUIDs and mux refs — must pass.
        assert!(is_safe_session_id_component(
            "0190f44d-89c0-7000-8000-000000000001"
        ));
        assert!(is_safe_session_id_component("mux:tmux-window:0"));
        assert!(is_safe_session_id_component("session_with_underscores"));
        assert!(is_safe_session_id_component("with-dash.and.dot"));

        // Path-traversal sentinels and embedded separators must fail.
        assert!(!is_safe_session_id_component(""));
        assert!(!is_safe_session_id_component("."));
        assert!(!is_safe_session_id_component(".."));
        assert!(!is_safe_session_id_component("../escape"));
        assert!(!is_safe_session_id_component("/abs"));
        assert!(!is_safe_session_id_component("\\abs"));
        assert!(!is_safe_session_id_component("a/b"));
        assert!(!is_safe_session_id_component("a\\b"));
        assert!(!is_safe_session_id_component("with\0null"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_event_kind_tags() {
        // Verify that we assign reasonable tags
        let thought = SessionEvent::thought("test".into(), None, 0);
        assert_eq!(session_event_kind_tag(&thought), EVENT_TAG_AGENT_MESSAGE);

        let tool = SessionEvent::tool_use(
            "bash".into(),
            "cmd".into(),
            "id".into(),
            ah_rest_api_contract::SessionToolStatus::Started,
            0,
        );
        assert_eq!(session_event_kind_tag(&tool), EVENT_TAG_TOOL_EXECUTION);

        let status = SessionEvent::status(SessionStatus::Running, 0);
        assert_eq!(session_event_kind_tag(&status), EVENT_TAG_SESSION_INFO);

        let input = SessionEvent::user_input("hello".into(), "text", None, None, 0);
        assert_eq!(session_event_kind_tag(&input), EVENT_TAG_USER_MESSAGE);
    }
}
