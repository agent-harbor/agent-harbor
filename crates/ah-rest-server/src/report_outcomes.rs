// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reported outcomes of the stored session reports, held in memory
//! (Hub Hot-Path Performance HHP-M3, L5).
//!
//! A listed session's `reportedOutcome` comes from its stored report,
//! `session-reports/<id>.json` beside the daemon database, which
//! `ah session report` writes from its own process
//! (`specs/Sub-Session-Reporting.md` § "How the result reaches the parent":
//! "Triage without opening every report"). The list read that file for
//! every listed session on every request: up to 200 reads per sidebar poll.
//!
//! Here the outcome of every report is held in memory, keyed by session,
//! with the file's modification time and size when it was read, and only
//! the outcome (one of four words), never the report's body:
//!
//! - **Filled at start**, off the request path: the directory is read on the
//!   blocking pool, a bounded number of files at a time.
//! - **Kept current by a watcher** on the directory (inotify on Linux,
//!   FSEvents on macOS): a changed file is read again, off the request path;
//!   a removed file's entry goes. A file that does not parse (a report
//!   being written, a truncated one) keeps the entry it had and is read again
//!   on its next event.
//! - **The watcher is not trusted for correctness.** While it is not running
//!   (it could not start, it reported an error or lost events and a rescan
//!   has not completed yet), a lookup checks each listed session's file: one
//!   `stat`, and a read only when the modification time or size changed. So
//!   a missed change costs a slower poll, never a wrong outcome.
//!
//! While the watcher runs and the scan has completed, a sidebar poll costs
//! no file access at all.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc;

/// The directory of the stored reports, beside the daemon database.
pub const REPORTS_DIRECTORY: &str = "session-reports";

/// A report larger than this is not read (as before the index).
const MAX_REPORT_BYTES: u64 = 4 * 1024 * 1024;

/// How many files the start-up scan reads before it yields the blocking
/// thread for [`SCAN_PAUSE`].
const SCAN_BATCH: usize = 64;
const SCAN_PAUSE: Duration = Duration::from_millis(5);

/// How long the index waits before trying to start its watcher again (the
/// reports directory does not exist yet, or the watcher could not start).
const WATCH_RETRY: Duration = Duration::from_secs(30);

/// One report's outcome, as of its file's modification time and size.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    modified: Option<SystemTime>,
    len: u64,
    outcome: Option<String>,
}

/// The reported outcomes of one reports directory. See the module docs.
pub struct ReportOutcomes {
    dir: PathBuf,
    entries: Mutex<HashMap<String, Entry>>,
    /// Whether the watcher runs and the last scan completed: lookups then
    /// trust the entries without touching the files.
    trusted: AtomicBool,
    /// The watcher, kept alive while the index is.
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    /// Report files read, and stated, by this index (for its tests and
    /// diagnostics).
    reads: AtomicU64,
    stats: AtomicU64,
}

/// The indexes, by reports directory (one per daemon database).
static INDEXES: OnceLock<Mutex<HashMap<PathBuf, Arc<ReportOutcomes>>>> = OnceLock::new();

impl ReportOutcomes {
    /// The index of the reports beside `database`, started (scan and
    /// watcher, in the background) on first use.
    pub fn for_database(database: &Path) -> Option<Arc<Self>> {
        let dir = database.parent()?.join(REPORTS_DIRECTORY);
        let indexes = INDEXES.get_or_init(Default::default);
        let mut indexes = indexes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = indexes.get(&dir) {
            return Some(Arc::clone(index));
        }
        let index = Self::start(dir.clone(), true);
        indexes.insert(dir, Arc::clone(&index));
        Some(index)
    }

    /// An index of `dir`, its scan started, with a watcher when `watch`.
    /// Needs a Tokio runtime.
    pub(crate) fn start(dir: PathBuf, watch: bool) -> Arc<Self> {
        let index = Arc::new(Self {
            dir,
            entries: Mutex::new(HashMap::new()),
            trusted: AtomicBool::new(false),
            watcher: Mutex::new(None),
            reads: AtomicU64::new(0),
            stats: AtomicU64::new(0),
        });
        let (changes, received) = mpsc::unbounded_channel();
        tokio::spawn(Arc::clone(&index).run(received, changes, watch));
        index
    }

    /// The outcomes of `session_ids` that have one: from memory while the
    /// index is trusted, else checked against their files.
    pub async fn outcomes(&self, session_ids: &[&str]) -> HashMap<String, String> {
        let trusted = self.trusted.load(Ordering::SeqCst);
        let mut found = HashMap::new();
        for session_id in session_ids {
            if !is_report_id(session_id) {
                continue;
            }
            let outcome = if trusted {
                self.lock().get(*session_id).and_then(|entry| entry.outcome.clone())
            } else {
                self.validated(session_id).await
            };
            if let Some(outcome) = outcome {
                found.insert((*session_id).to_string(), outcome);
            }
        }
        found
    }

    /// Whether lookups are answered from memory alone.
    pub fn is_trusted(&self) -> bool {
        self.trusted.load(Ordering::SeqCst)
    }

    /// Report files read since the index started.
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    /// Report files stated since the index started.
    pub fn stats(&self) -> u64 {
        self.stats.load(Ordering::SeqCst)
    }

    /// `session_id`'s outcome, checked against its file: a `stat`, and a read
    /// only when the file changed since its entry was made.
    async fn validated(&self, session_id: &str) -> Option<String> {
        let path = self.path_of(session_id);
        self.stats.fetch_add(1, Ordering::SeqCst);
        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            self.lock().remove(session_id);
            return None;
        };
        let modified = metadata.modified().ok();
        let len = metadata.len();
        if let Some(entry) = self.lock().get(session_id) {
            if entry.modified == modified && entry.len == len {
                return entry.outcome.clone();
            }
        }
        let path_for_read = path.clone();
        let outcome = tokio::task::spawn_blocking(move || read_outcome(&path_for_read, len))
            .await
            .ok()?;
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.apply(session_id, modified, len, outcome)
    }

    /// Record a read of `session_id`'s file: its outcome, or, for a file that
    /// did not parse, the entry it had (read again when it changes next).
    fn apply(
        &self,
        session_id: &str,
        modified: Option<SystemTime>,
        len: u64,
        read: ReadOutcome,
    ) -> Option<String> {
        let mut entries = self.lock();
        match read {
            ReadOutcome::Parsed(outcome) => {
                entries.insert(
                    session_id.to_string(),
                    Entry {
                        modified,
                        len,
                        outcome: outcome.clone(),
                    },
                );
                outcome
            }
            ReadOutcome::Unreadable => {
                entries.get(session_id).and_then(|entry| entry.outcome.clone())
            }
        }
    }

    /// Start the watcher on the directory; `false` when it cannot run (no
    /// directory yet: nothing is created here, and the lookups then check
    /// each listed session's file, which costs a failed `stat` while there
    /// are none).
    fn watch(self: &Arc<Self>, changes: mpsc::UnboundedSender<Change>) -> bool {
        use notify::Watcher as _;
        if !self.dir.is_dir() {
            return false;
        }
        let watcher = notify::RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                let change = match event {
                    Ok(event) if event.need_rescan() => Change::Rescan,
                    // A read changes nothing, and the index's own reads of a
                    // report would otherwise come back as events and be read
                    // again, without end (`notify`'s inotify backend always
                    // reports opens).
                    Ok(event) if !changes_content(&event.kind) => return,
                    Ok(event) => Change::Paths(event.paths),
                    Err(error) => {
                        tracing::warn!(%error, "the session reports watcher failed; rescanning");
                        Change::Rescan
                    }
                };
                let _ = changes.send(change);
            },
            notify::Config::default().with_follow_symlinks(false),
        );
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!(%error, "the session reports watcher cannot start; outcomes are checked per lookup");
                return false;
            }
        };
        if let Err(error) = watcher.watch(&self.dir, notify::RecursiveMode::NonRecursive) {
            tracing::warn!(dir = %self.dir.display(), %error, "the session reports directory cannot be watched; outcomes are checked per lookup");
            return false;
        }
        *self.watcher.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(watcher);
        true
    }

    /// The index's background task: the watcher (retried every
    /// [`WATCH_RETRY`] until it runs: the directory appears with the first
    /// report), the scan, then the watcher's changes. Lookups check the files
    /// until the watcher runs and a scan after its start completed.
    async fn run(
        self: Arc<Self>,
        mut received: mpsc::UnboundedReceiver<Change>,
        changes: mpsc::UnboundedSender<Change>,
        watch: bool,
    ) {
        self.scan().await;
        if !watch {
            return;
        }
        while !self.watch(changes.clone()) {
            tokio::time::sleep(WATCH_RETRY).await;
        }
        // Reports written before the watcher started are read again.
        self.scan().await;
        self.trusted.store(true, Ordering::SeqCst);
        while let Some(change) = received.recv().await {
            match change {
                Change::Paths(paths) => {
                    for path in paths {
                        if let Some(session_id) = report_id_of(&path) {
                            self.reload(&session_id).await;
                        }
                    }
                }
                Change::Rescan => {
                    // Until the rescan completes, lookups check the files.
                    self.trusted.store(false, Ordering::SeqCst);
                    self.scan().await;
                    self.trusted.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    /// Read every report in the directory, a batch at a time, dropping the
    /// entries of files that are gone.
    async fn scan(&self) {
        let dir = self.dir.clone();
        let listed = tokio::task::spawn_blocking(move || {
            std::fs::read_dir(&dir)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter_map(|entry| report_id_of(&entry.path()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        let present = listed.iter().cloned().collect::<std::collections::HashSet<_>>();
        self.lock().retain(|session_id, _| present.contains(session_id));
        for batch in listed.chunks(SCAN_BATCH) {
            for session_id in batch {
                self.reload(session_id).await;
            }
            tokio::time::sleep(SCAN_PAUSE).await;
        }
    }

    /// Read `session_id`'s file again (an event or the scan): its entry goes
    /// when the file is gone.
    async fn reload(&self, session_id: &str) {
        let path = self.path_of(session_id);
        let read = tokio::task::spawn_blocking(move || {
            let metadata = std::fs::metadata(&path).ok()?;
            let len = metadata.len();
            Some((metadata.modified().ok(), len, read_outcome(&path, len)))
        })
        .await
        .ok()
        .flatten();
        match read {
            Some((modified, len, outcome)) => {
                self.reads.fetch_add(1, Ordering::SeqCst);
                self.apply(session_id, modified, len, outcome);
            }
            None => {
                self.lock().remove(session_id);
            }
        }
    }

    fn path_of(&self, session_id: &str) -> PathBuf {
        self.dir.join(format!("{session_id}.json"))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What the watcher reported.
enum Change {
    Paths(Vec<PathBuf>),
    /// Events were lost, or the watcher failed: read the directory again.
    Rescan,
}

/// Whether an event of `kind` can change what a report file holds: a write,
/// a creation, a removal or a rename, and not an open or a read.
fn changes_content(kind: &notify::EventKind) -> bool {
    use notify::event::{AccessKind, AccessMode, EventKind};
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        _ => true,
    }
}

/// A report file read for its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReadOutcome {
    /// The report parsed; its outcome, when it states one of the four words.
    Parsed(Option<String>),
    /// The file did not parse (being written, truncated) or could not be
    /// read: the outcome known before stands.
    Unreadable,
}

/// The outcome `path`'s report states (`reportedOutcome`, one of its four
/// words), reading at most [`MAX_REPORT_BYTES`].
fn read_outcome(path: &Path, len: u64) -> ReadOutcome {
    if len > MAX_REPORT_BYTES {
        return ReadOutcome::Parsed(None);
    }
    let Ok(bytes) = std::fs::read(path) else {
        return ReadOutcome::Unreadable;
    };
    let Ok(report) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return ReadOutcome::Unreadable;
    };
    ReadOutcome::Parsed(
        report
            .get("reportedOutcome")
            .and_then(serde_json::Value::as_str)
            .and_then(ah_notification_routing::ReportedOutcome::from_word)
            .map(|outcome| outcome.as_str().to_string()),
    )
}

/// Whether `session_id` can name a report file: no path separator or
/// parent reference, the characters a session id has.
fn is_report_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && !session_id.contains("..")
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// The session a report file is of: `<id>.json` with a valid id.
fn report_id_of(path: &Path) -> Option<String> {
    if path.extension()? != "json" {
        return None;
    }
    let session_id = path.file_stem()?.to_str()?;
    is_report_id(session_id).then(|| session_id.to_string())
}

#[cfg(test)]
#[path = "report_outcomes_tests.rs"]
mod tests;
