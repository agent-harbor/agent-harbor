// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git fallback for the session start/end snapshot contract in REST-Service/API.md.
//! Endpoints are owned by the host session store. Private refs retain objects,
//! but are checked against host ids; a verified host copy supplies each diff.

use ah_local_db::session_git_state::git_output;
use ah_rest_api_contract::SnapshotDiffFileStat;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Repository {
    path: PathBuf,
    /// HEAD at launch is retained even when a dirty launch needs a different tree.
    head: Option<String>,
    start: String,
    end: Option<String>,
    #[serde(default)]
    capture_error: Option<String>,
    /// Blob holding the host fingerprints recorded with the launch baseline
    /// (see [`Fingerprints`]). Later captures re-read only files whose
    /// metadata no longer matches; a missing or altered blob only costs a
    /// full re-hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stat: Option<String>,
    /// The commit `HEAD` named when the end tree was captured; with `head`
    /// it bounds the session's `start..end` commit range for badge
    /// attribution (`specs/Public-Telemetry-Badges.md`). `None` on an unborn
    /// branch, and in a manifest written before badge attribution.
    #[serde(default)]
    end_head: Option<String>,
    /// Every commit a ref pointed at when the session launched: history
    /// that already existed, which is never attributed to the session.
    #[serde(default)]
    start_tips: Vec<String>,
    /// The repository was part of the workspace at launch. A repository that
    /// appeared later (a clone, a nested checkout) brought its history with
    /// it, so no commit is attributed from its range.
    #[serde(default)]
    at_launch: bool,
    /// The launch stopped waiting for its baseline before this repository's
    /// capture finished, so the agent was already running when it was taken
    /// and its "before" side may hold the agent's earliest writes
    /// (`specs/CLI/session.md` § "Capture cost", the launch wait).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    after_launch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Inspection {
    workspace: PathBuf,
    repositories: Vec<Repository>,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    finalized: bool,
    #[serde(skip)]
    retained: bool,
    /// When the baseline was captured, Unix seconds: commits committed
    /// earlier are never the session's. 0 in a manifest written before
    /// badge attribution.
    #[serde(default)]
    started_at: u64,
    /// Set while the launch baseline is still being captured, to the pid of
    /// the process capturing it: a launch that stopped waiting for it
    /// publishes this marker first, so every other process sees that a capture
    /// is under way instead of no baseline (and does not start its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_owner: Option<u32>,
    /// Why a launch baseline that was being captured in the background could
    /// not be captured; the session then has no usable baseline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline_error: Option<String>,
    /// Tells this inspection's capture work to stop (SESSEND-AREQ1). Never
    /// stored; a loaded or cloned inspection that is not given one runs to
    /// completion.
    #[serde(skip)]
    abandon: Abandon,
}

/// Capture work that was told to stop because the session's end gave up
/// waiting for it (SESSEND-AREQ1, `specs/CLI/session.md` § "Bounded exit").
#[derive(Debug, Clone, thiserror::Error)]
#[error("abandoned: the session's end stopped waiting for it at the end bound")]
pub struct Abandoned;

/// Whether `error` is, or was caused by, an [`Abandoned`] step.
#[must_use]
pub fn is_abandoned(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<Abandoned>())
}

/// Tells capture work on the blocking pool to stop: set by whoever stops
/// waiting for it, or reached at its deadline. The work checks it between
/// files and between Git commands, and each Git command has its own deadline
/// ([`git_output`]), so stopping takes at most one Git command. A default
/// value is never set: live captures and tests run to completion.
#[derive(Debug, Clone, Default)]
pub(crate) struct Abandon {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    deadline: Option<std::time::Instant>,
}

impl Abandon {
    /// Set at `deadline`, or earlier by [`Self::set`].
    fn at(deadline: std::time::Instant) -> Self {
        Self {
            flag: std::sync::Arc::default(),
            deadline: Some(deadline),
        }
    }

    /// The same flag without the deadline: for the steps after the capture
    /// (pinning, attribution), which get the grace after the deadline and
    /// stop only when whoever waits for them gives up.
    fn without_deadline(&self) -> Self {
        Self {
            flag: self.flag.clone(),
            deadline: None,
        }
    }

    /// Tell the work sharing this value to stop.
    fn set(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn is_set(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::SeqCst)
            || self.deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }

    /// `Err(Abandoned)` once the work has been told to stop.
    fn check(&self) -> Result<()> {
        if self.is_set() {
            return Err(Abandoned.into());
        }
        Ok(())
    }
}

/// The end bound when `AH_SESSION_END_GIT_TIMEOUT_MS` is not set
/// (SESSEND-AREQ1). A workspace of a few repositories finishes its end well
/// within it. A campaign root of hundreds of repositories may not, and then
/// it records the repositories it captured and exits instead of holding its
/// terminal pane.
pub const DEFAULT_SESSION_END_GIT_BOUND: std::time::Duration = std::time::Duration::from_secs(120);

/// The most grace an abandoned step gets to stop and say so after the end
/// bound ran out (`specs/CLI/session.md` § "Bounded exit").
const MAX_ABANDON_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// A duration in milliseconds from the environment variable `name`, or
/// `default` when it is unset or not a number (which is reported).
fn duration_ms_from_env(name: &str, default: std::time::Duration) -> std::time::Duration {
    let Ok(value) = std::env::var(name) else {
        return default;
    };
    value.trim().parse::<u64>().map_or_else(
        |_| {
            tracing::warn!(
                value,
                variable = name,
                default_ms = default.as_millis() as u64,
                "not a number of milliseconds; using the default"
            );
            default
        },
        std::time::Duration::from_millis,
    )
}

/// When a session's end Git finalization (finishing the launch baseline,
/// capturing the end, pinning and attributing it) must give up
/// (SESSEND-AREQ1). One value is shared by every step of one end, so the end
/// as a whole is bounded, not each step.
#[derive(Debug, Clone, Copy)]
pub struct EndDeadline {
    at: tokio::time::Instant,
    bound: std::time::Duration,
}

impl EndDeadline {
    /// The deadline `bound` from now.
    #[must_use]
    pub fn after(bound: std::time::Duration) -> Self {
        Self {
            at: tokio::time::Instant::now() + bound,
            bound,
        }
    }

    /// The deadline the end bound from now: `AH_SESSION_END_GIT_TIMEOUT_MS`
    /// when set, else [`DEFAULT_SESSION_END_GIT_BOUND`].
    #[must_use]
    pub fn from_env() -> Self {
        Self::after(duration_ms_from_env(
            "AH_SESSION_END_GIT_TIMEOUT_MS",
            DEFAULT_SESSION_END_GIT_BOUND,
        ))
    }

    /// The whole bound this deadline was set with.
    #[must_use]
    pub fn bound(&self) -> std::time::Duration {
        self.bound
    }

    /// How long remains before the deadline (zero once it passed).
    #[must_use]
    pub fn remaining(&self) -> std::time::Duration {
        self.at.saturating_duration_since(tokio::time::Instant::now())
    }

    /// How long a step told to stop at the deadline is still waited for.
    fn grace(&self) -> std::time::Duration {
        self.bound.min(MAX_ABANDON_GRACE)
    }

    fn abandon(&self) -> Abandon {
        Abandon::at(self.at.into_std())
    }
}

/// Whether a session's stored launch baseline can be inspected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaselineStatus {
    Ready,
    /// A live process is still capturing it.
    Capturing,
    /// It will never be complete: the capturing process is gone, or the
    /// capture failed.
    Interrupted(String),
}

/// Whether the process `pid` still exists: Unix `kill(pid, 0)` (`EPERM`
/// means it exists under another user), Windows `GetExitCodeProcess`. A pid
/// the system has since reused for another process reads as alive.
fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 performs only the existence and permission check.
        let sent = unsafe { libc::kill(pid, 0) };
        sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: the handle is checked before use and closed exactly once;
        // `code` outlives the call that writes it.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0u32;
            let queried = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            queried != 0 && code == STILL_ACTIVE as u32
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = pid;
        true
    }
}

#[derive(Clone)]
pub(crate) struct Diff {
    pub diff: String,
    pub stat: String,
    pub files: Vec<SnapshotDiffFileStat>,
}

/// Public-safe inspection failures. Git stderr and host paths stay in logs.
#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum IncompleteInspection {
    #[error("terminal session has no captured ending snapshot (manifest not finalized)")]
    Unfinalized,
    #[error("terminal session has no captured ending snapshot for {0}")]
    MissingEnd(PathBuf),
    #[error("repository {0}: capture failed at end")]
    CaptureFailed(PathBuf),
    #[error("repository {0}: inspection incomplete")]
    Unavailable(PathBuf),
}

/// The live capture a request needs did not finish within the answer
/// deadline, or a host cache it needs stayed busy as long
/// (`specs/CLI/session.md` § "ah session files/file/diff", "Answering while
/// a capture runs"). Retryable: the capture keeps running, and a retry after
/// `retry_after` is answered from it.
#[derive(Debug, Clone, thiserror::Error)]
#[error("the session's changes are still being captured")]
pub(crate) struct CaptureInProgress {
    pub retry_after: std::time::Duration,
}

impl CaptureInProgress {
    fn now() -> Self {
        Self {
            retry_after: RETRY_AFTER,
        }
    }
}

/// How long a request waits for a live capture by default: well under the
/// 30 s a server relaying for a direct session waits for its origin
/// (`daemon_channel::DAEMON_ANSWER_TIMEOUT`), leaving room for the relay.
const DEFAULT_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
/// The most `AH_INSPECTION_ANSWER_DEADLINE_MS` may ask for, so the answer
/// still reaches a relaying server in time.
const MAX_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
/// When a request refused with [`CaptureInProgress`] is told to retry.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
/// How long any request may reuse a finished live capture.
const LIVE_REUSE: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a capture that finished after its requests gave up waiting is
/// kept for the first request that comes back for it.
const UNCOLLECTED_REUSE: std::time::Duration = std::time::Duration::from_secs(60);

tokio::task_local! {
    /// Set while a read the hub relays for a daemon runs (see [`relayed`]).
    static RELAYED_READ: ();
}

/// Run `read` as a read the hub relays for a daemon. A relayed read never waits
/// for a live capture: while one is running it is refused `inspection_in_progress`
/// at once, so the hub's short relay timeout is never hit by a capture still
/// running (specs/WebUI-Task-Page-Load-Budget.md, PLB-AREQ7).
pub async fn relayed<F: std::future::Future>(read: F) -> F::Output {
    RELAYED_READ.scope((), read).await
}

/// Whether the current read is one the hub relays.
fn is_relayed() -> bool {
    RELAYED_READ.try_with(|_| ()).is_ok()
}

/// Run a blocking inspection `operation` on a blocking thread. A read relayed
/// by [`relayed`] stays relayed on that thread, because task-locals do not follow
/// `spawn_blocking`.
pub(crate) async fn blocking_read<T, F>(operation: F) -> Result<T, tokio::task::JoinError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let relayed = is_relayed();
    tokio::task::spawn_blocking(move || {
        if relayed {
            RELAYED_READ.sync_scope((), operation)
        } else {
            operation()
        }
    })
    .await
}

/// The answer deadline: `AH_INSPECTION_ANSWER_DEADLINE_MS` when set (capped at
/// [`MAX_ANSWER_DEADLINE`]), else [`DEFAULT_ANSWER_DEADLINE`].
fn answer_deadline() -> std::time::Duration {
    std::env::var("AH_INSPECTION_ANSWER_DEADLINE_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(DEFAULT_ANSWER_DEADLINE, |ms| {
            std::time::Duration::from_millis(ms).min(MAX_ANSWER_DEADLINE)
        })
}

/// Test seam: `AH_TEST_INSPECTION_CAPTURE_DELAY_MS` makes every live capture
/// take at least that long, so a test can hold a capture in progress the way
/// a working copy of tens of thousands of files does without building one.
/// Capped at two minutes, and honoured only by a debug build: a release build
/// cannot be slowed down by it.
fn test_capture_delay() {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("AH_TEST_INSPECTION_CAPTURE_DELAY_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(120_000)));
    }
}

/// One session's live capture. The mutex guards only the bookkeeping below
/// and is never held during Git work; a request waits for a running capture
/// on `done`, bounded by the answer deadline, while the capture itself runs
/// on its own thread and outlives any request that gave up on it.
#[derive(Default)]
struct LiveCapture {
    slot: std::sync::Mutex<LiveSlot>,
    done: std::sync::Condvar,
}

#[derive(Default)]
struct LiveSlot {
    running: bool,
    /// Captures finished so far. A request that arrived when this was `n`
    /// takes the outcome of capture `n + 1` (or later) as its own answer.
    finished: u64,
    last: Option<FinishedCapture>,
}

struct FinishedCapture {
    at: std::time::Instant,
    number: u64,
    outcome: std::result::Result<Diff, CaptureFailure>,
    /// Whether a request has been answered from it.
    collected: bool,
}

impl FinishedCapture {
    /// Whether a request that arrived after this capture finished may be
    /// answered from it.
    fn reusable(&self) -> bool {
        let age = self.at.elapsed();
        self.outcome.is_ok() && (age < LIVE_REUSE || (!self.collected && age < UNCOLLECTED_REUSE))
    }
}

/// A capture's failure, kept so every request that waited for it gets it
/// with the same type the handlers map to a status.
#[derive(Clone)]
enum CaptureFailure {
    Incomplete(IncompleteInspection),
    InProgress(CaptureInProgress),
    Other(String),
}

impl From<anyhow::Error> for CaptureFailure {
    fn from(error: anyhow::Error) -> Self {
        if let Some(reason) = error.downcast_ref::<IncompleteInspection>() {
            Self::Incomplete(reason.clone())
        } else if let Some(busy) = error.downcast_ref::<CaptureInProgress>() {
            Self::InProgress(busy.clone())
        } else {
            Self::Other(format!("{error:#}"))
        }
    }
}

impl From<CaptureFailure> for anyhow::Error {
    fn from(failure: CaptureFailure) -> Self {
        match failure {
            CaptureFailure::Incomplete(reason) => reason.into(),
            CaptureFailure::InProgress(busy) => busy.into(),
            CaptureFailure::Other(message) => anyhow::anyhow!(message),
        }
    }
}

// Even short host-only cache critical sections use a bounded wait. No cache
// holder can leave another request waiting forever, and a wait that runs out
// is the retryable "still being captured", never an internal error.
fn cache_lock<T>(cache: &std::sync::Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match cache.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                anyhow::bail!("inspection cache poisoned")
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    tracing::warn!("inspection cache wait timed out");
                    return Err(CaptureInProgress::now().into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

fn live_capture(workspace: &Path, session_id: &str) -> Result<std::sync::Arc<LiveCapture>> {
    type Cache = std::collections::HashMap<(PathBuf, String), std::sync::Arc<LiveCapture>>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let mut cache = cache_lock(CACHE.get_or_init(Default::default))?;
    // In-flight callers and running captures retain their slot. Never wait on
    // a session lock while holding the process-wide map lock.
    cache.retain(|_, entry| {
        std::sync::Arc::strong_count(entry) > 1
            || entry.slot.try_lock().map_or(true, |slot| {
                slot.running || slot.last.as_ref().is_some_and(FinishedCapture::reusable)
            })
    });
    Ok(cache
        .entry((workspace.to_path_buf(), session_id.to_owned()))
        .or_default()
        .clone())
}

/// Cache only host-observed stat data, never the agent's index flags/stat cache.
/// Unix ctime catches writes followed by restoring mtime; racy (same-second)
/// entries are re-read. On platforms without that fingerprint we hash again.
#[derive(Clone, Serialize, Deserialize)]
struct CachedBlob {
    fingerprint: String,
    oid: String,
    mode: String,
}
type StatCache = std::collections::HashMap<String, CachedBlob>;
type RepoStatCaches = std::collections::HashMap<PathBuf, (std::time::Instant, StatCache)>;
fn stat_caches() -> &'static std::sync::Mutex<RepoStatCaches> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<RepoStatCaches>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}
fn fingerprint(
    metadata: &fs::Metadata,
    lfs: bool,
    indexed_mode: Option<&&str>,
    trust_mode: bool,
) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        if metadata.ctime() < 0 || metadata.ctime() as u64 >= now.saturating_sub(1) {
            return None;
        }
        Some(format!(
            "{}:{}:{}:{}:{}:{}:{}:{}:{}:{lfs}:{indexed_mode:?}:{trust_mode}",
            metadata.dev(),
            metadata.ino(),
            metadata.len(),
            metadata.mode(),
            metadata.nlink(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec()
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = (metadata, lfs, indexed_mode, trust_mode);
        None
    }
}

/// The tree mode capture records for a regular file. With core.filemode=false
/// (notably Windows) the index, not permission bits, is authoritative.
fn file_mode<'a>(
    metadata: &fs::Metadata,
    trust_file_mode: bool,
    indexed_mode: Option<&&'a str>,
) -> &'a str {
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = {
        let _ = metadata;
        false
    };
    if trust_file_mode {
        if executable { "100755" } else { "100644" }
    } else {
        indexed_mode.copied().unwrap_or("100644")
    }
}

/// One stage-0 entry of the user's index with the stat data Git recorded for
/// it, as `git ls-files --stage --debug` prints it. The index stores every
/// stat field truncated to 32 bits: https://git-scm.com/docs/index-format
// The stat fields are compared only on unix (`index_matches`); elsewhere just
// the object id is.
#[cfg_attr(not(unix), allow(dead_code))]
struct IndexEntry {
    oid: String,
    ctime: (u32, u32),
    mtime: (u32, u32),
    ino: u32,
    uid: u32,
    gid: u32,
    size: u32,
}

type IndexListing<'a> = (
    std::collections::HashMap<&'a str, &'a str>,
    std::collections::HashMap<&'a str, IndexEntry>,
);

/// Parse `ls-files --stage --debug -z`: each NUL-terminated `mode oid
/// stage\tpath` record is followed by five newline-terminated stat lines
/// (Git's `print_debug` in builtin/ls-files.c). Returns every entry's mode,
/// and the stat data of the stage-0 entries.
fn parse_index_listing(listing: &str) -> IndexListing<'_> {
    let mut modes = std::collections::HashMap::new();
    let mut entries = std::collections::HashMap::new();
    let mut rest = listing;
    while let Some((record, after)) = rest.split_once('\0') {
        let mut lines = after.splitn(6, '\n');
        let debug = [(); 5].map(|()| lines.next().unwrap_or_default());
        rest = lines.next().unwrap_or_default();
        let Some((metadata, path)) = record.split_once('\t') else {
            continue;
        };
        let mut fields = metadata.split(' ');
        let (Some(mode), Some(oid), Some(stage)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        modes.insert(path, mode);
        if stage != "0" {
            continue;
        }
        // `  ctime: S:N`, `  mtime: S:N`, `  dev: D\tino: I`, `  uid: U\tgid:
        // G` and `  size: S\tflags: F`. Flags are deliberately never read, so
        // assume-unchanged and skip-worktree cannot mark a change unchanged.
        let values = debug
            .iter()
            .flat_map(|line| line.split('\t'))
            .filter_map(|field| field.trim().split_once(": "))
            .collect::<std::collections::HashMap<_, _>>();
        let number = |key: &str| values.get(key)?.parse::<u32>().ok();
        let time = |key: &str| {
            let (seconds, nanoseconds) = values.get(key)?.split_once(':')?;
            Some((seconds.parse().ok()?, nanoseconds.parse().ok()?))
        };
        let (Some(ctime), Some(mtime), Some(ino), Some(uid), Some(gid), Some(size)) = (
            time("ctime"),
            time("mtime"),
            number("ino"),
            number("uid"),
            number("gid"),
            number("size"),
        ) else {
            continue;
        };
        entries.insert(
            path,
            IndexEntry {
                oid: oid.to_owned(),
                ctime,
                mtime,
                ino,
                uid,
                gid,
                size,
            },
        );
    }
    (modes, entries)
}

/// Whether the user's index recorded exactly this regular file's current stat
/// data before the index was written. A file modified in the same tick the
/// index was written could have changed again unseen (Git's "racy clean"
/// case, https://git-scm.com/docs/racy-git), so such an entry is not trusted.
fn index_matches(entry: &IndexEntry, metadata: &fs::Metadata, written: (i64, i64)) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let truncated = |value: i64| value as u32;
        metadata.is_file()
            && (metadata.mtime(), metadata.mtime_nsec()) < written
            && entry.mtime
                == (
                    truncated(metadata.mtime()),
                    truncated(metadata.mtime_nsec()),
                )
            && entry.ctime
                == (
                    truncated(metadata.ctime()),
                    truncated(metadata.ctime_nsec()),
                )
            && entry.ino == metadata.ino() as u32
            && entry.uid == metadata.uid()
            && entry.gid == metadata.gid()
            && entry.size == metadata.len() as u32
    }
    #[cfg(not(unix))]
    {
        let _ = (entry, metadata, written);
        false
    }
}

/// When the user's index was written, the stamp Git's own racy check compares
/// entries with (https://git-scm.com/docs/racy-git). A split index's shared
/// parts say nothing here: every read of one resets its mtime to keep it from
/// expiring (`freshen_shared_index` in Git's read-cache.c), and an older
/// generation left behind would make every newer file look racy. When Git
/// writes a split index it smudges a racy entry whose content changed, so an
/// entry that came from the shared part is as safe as any other.
/// What the user's index file looked like when a capture read it: when it was
/// written (the bound [`index_matches`] holds entries to) and when its inode
/// last changed. A capture compares two stamps to tell that the index was not
/// rewritten while it listed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexStamp {
    written: (i64, i64),
    changed: (i64, i64),
    ino: u64,
    size: u64,
}

impl IndexStamp {
    /// The index was last changed at least [`AGENT_START_MARGIN`] before
    /// `agent_start`, so nothing the agent did is in it. The inode change
    /// time is set by the kernel on every write, rename and `utimensat`, and
    /// an unprivileged process cannot set it back, unlike the modification
    /// time. The margin covers the kernel's coarse clock, which can stamp a
    /// write slightly earlier than the moment the launch read.
    fn predates(&self, agent_start: std::time::SystemTime) -> bool {
        let (Ok(seconds), Ok(nanos)) =
            (u64::try_from(self.changed.0), u32::try_from(self.changed.1))
        else {
            return false;
        };
        let changed = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanos);
        changed + AGENT_START_MARGIN <= agent_start
    }
}

/// How long before the agent may start an index must have last changed for an
/// after-launch capture to trust it ([`IndexStamp::predates`]).
const AGENT_START_MARGIN: std::time::Duration = std::time::Duration::from_secs(1);

fn index_stamp(index: &Path) -> Option<IndexStamp> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(index).ok()?;
        Some(IndexStamp {
            written: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            ino: metadata.ino(),
            size: metadata.len(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = index;
        None
    }
}

/// When a launch stopped waiting for its baseline and let the agent start
/// (`specs/CLI/session.md` § "Capture cost", "After launch"). Unset while the
/// launch still waits: the agent cannot be running yet.
#[derive(Debug, Default)]
pub(crate) struct Launch(std::sync::OnceLock<std::time::SystemTime>);

impl Launch {
    /// The agent may start from now on. Marked before the agent is started,
    /// so whatever the agent writes is later than this moment.
    fn start(&self) {
        let _ = self.0.set(std::time::SystemTime::now());
    }

    /// A launch whose agent may have started at `at`.
    #[cfg(test)]
    fn started_at(at: std::time::SystemTime) -> Self {
        let launch = Self::default();
        let _ = launch.0.set(at);
        launch
    }

    fn started(&self) -> bool {
        self.0.get().is_some()
    }

    fn agent_start(&self) -> Option<std::time::SystemTime> {
        self.0.get().copied()
    }
}

/// Host fingerprints of the launch capture, persisted beside the baseline as
/// a blob whose id is kept in the host store. Loading re-hashes the blob, so
/// an agent that rewrites the object cannot make a later capture reuse a stale
/// id; it can only force a full re-hash.
type Fingerprints = std::collections::BTreeMap<String, CachedBlob>;

fn load_fingerprints(repo: &Path, oid: &str) -> Result<StatCache> {
    use std::io::{Seek, Write};
    let bytes = git(repo, &["cat-file", "blob", oid])?;
    let mut stdin = tempfile::tempfile()?;
    stdin.write_all(&bytes)?;
    stdin.rewind()?;
    let output = git_output(
        command(repo)
            .args(["hash-object", "--no-filters", "--stdin"])
            .stdin(std::process::Stdio::from(stdin)),
        None,
    )?;
    ensure!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == oid,
        "launch fingerprints do not match their recorded id"
    );
    Ok(serde_json::from_slice::<Fingerprints>(&bytes)?.into_iter().collect())
}

/// What capturing one repository produced.
struct Captured {
    tree: String,
    /// The fingerprint blob; written only for a launch baseline.
    stat: Option<String>,
    hashed: usize,
    reused: usize,
}

// https://github.com/git-lfs/git-lfs/blob/main/docs/spec.md
fn valid_lfs_pointer(bytes: &[u8]) -> bool {
    // LFS passes empty files through and preserves unknown extension keys.
    if bytes.is_empty() {
        return true;
    }
    if bytes.len() >= 1024 || !bytes.ends_with(b"\n") {
        return false;
    }
    let Ok(pointer) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut lines = pointer.split_terminator('\n');
    if !matches!(
        lines.next(),
        Some(
            "version https://git-lfs.github.com/spec/v1"
                | "version https://hawser.github.com/spec/v1"
        )
    ) {
        return false;
    }
    let mut previous = "";
    let mut oid = false;
    let mut size = false;
    for line in lines {
        let Some((key, value)) = line.split_once(' ') else {
            return false;
        };
        if key <= previous
            || value.is_empty()
            || value.contains('\r')
            || !key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        {
            return false;
        }
        previous = key;
        match key {
            "oid" => {
                oid = value.strip_prefix("sha256:").is_some_and(|hash| {
                    hash.len() == 64
                        && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            }
            "size" => size = value.parse::<u64>().is_ok_and(|n| n.to_string() == value),
            "version" => return false,
            _ => {}
        }
    }
    oid && size
}

#[cfg(test)]
thread_local! { static GIT_COMMANDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; static HASHED_FILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// The repositories whose end [`Inspection::capture_with`] took from the launch
/// tree unchanged, by path; tests running at once each look for their own.
#[cfg(test)]
static UNCHANGED_ENDS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
/// How many progress reports the launch's reporter thread has logged, so a
/// test can hold a capture open until one arrives.
#[cfg(test)]
static BASELINE_REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The most repositories a launch baseline has captured at once.
#[cfg(test)]
static MOST_CAPTURES_AT_ONCE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
thread_local! {
    /// Runs right after the launch read the index listing, where a concurrent
    /// Git command could rewrite the index.
    static INDEX_LISTED: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
}

/// Test seam: how every repository capture in one workspace behaves, so a
/// test can stand in for a producer that is slow, never completes, or dies.
/// Keyed by the canonical workspace, so tests running at once do not see each
/// other's holds; the captures run on worker threads, which a thread-local
/// would not reach.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
enum CaptureHold {
    /// Block until the test removes the hold, ignoring every request to stop:
    /// a producer that never completes.
    Forever,
    /// Take this long per repository, or less once the capture is told to
    /// stop.
    Each(std::time::Duration),
    /// Panic: the producer dies before it publishes anything.
    Panic,
    /// Capture at full speed, but take this long per repository in badge
    /// attribution, or less once it is told to stop ([`held_attribution`]).
    AttributeEach(std::time::Duration),
}

/// Each held workspace, its hold, and how many of its captures are inside
/// the hold right now.
#[cfg(test)]
type HeldWorkspace = (
    PathBuf,
    CaptureHold,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
);

#[cfg(test)]
static CAPTURE_HOLDS: std::sync::Mutex<Vec<HeldWorkspace>> = std::sync::Mutex::new(Vec::new());

/// Apply the workspace's [`CaptureHold`], if a test set one; `stop` says
/// whether the capture has been told to stop.
#[cfg(test)]
fn held_capture(workspace: &Path, stop: &dyn Fn() -> bool) {
    let find = || {
        CAPTURE_HOLDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(held, _, _)| held == workspace)
            .map(|(_, hold, inside)| (*hold, inside.clone()))
    };
    let hold = || find().map(|(hold, _)| hold);
    let Some((first, inside)) = find() else {
        return;
    };
    /// Counts this capture as inside the hold until it leaves, unwinding
    /// included.
    struct Inside(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Inside {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    inside.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _inside = Inside(inside);
    let tick = std::time::Duration::from_millis(10);
    match first {
        CaptureHold::AttributeEach(_) => {}
        CaptureHold::Panic => panic!("test: the session's Git capture died"),
        CaptureHold::Each(each) => {
            let until = std::time::Instant::now() + each;
            while std::time::Instant::now() < until && !stop() {
                std::thread::sleep(tick);
            }
        }
        CaptureHold::Forever => {
            while hold().is_some() {
                std::thread::sleep(tick);
            }
        }
    }
}

/// Apply the workspace's [`CaptureHold::AttributeEach`], if a test set one,
/// to one repository's badge attribution; `stop` says whether attribution
/// has been told to stop.
#[cfg(test)]
fn held_attribution(workspace: &Path, stop: &dyn Fn() -> bool) {
    let hold = CAPTURE_HOLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(held, _, _)| held == workspace)
        .map(|(_, hold, _)| *hold);
    if let Some(CaptureHold::AttributeEach(each)) = hold {
        let until = std::time::Instant::now() + each;
        while std::time::Instant::now() < until && !stop() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

fn command(repo: &Path) -> Command {
    #[cfg(test)]
    GIT_COMMANDS.with(|count| count.set(count.get() + 1));
    let mut command = Command::new("git");
    // Git runs as the server's child: it gets none of the server's secrets
    // (ah_core::server_secrets), and keeps everything else it needs (HOME,
    // PATH, SSH_AUTH_SOCK, the locale); the GIT_* settings below follow.
    ah_core::server_secrets::scrub_std(&mut command);
    command.stdin(std::process::Stdio::null());
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    command
        .args([
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(repo);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    command.env("GIT_WORK_TREE", repo).env("GIT_NO_LAZY_FETCH", "1");
    command
}

/// Copy the endpoint graph into a fresh host repository and verify it before
/// reading. Source config, attributes, replacement refs and rewritten loose
/// objects cannot influence a diff after this boundary. index-pack checks object
/// hashes and graph links; fsck checks the expected root ids actually arrived.
fn verified_repository(repo: &Path, start: &str, end: &str) -> Result<tempfile::TempDir> {
    use std::io::{Seek, Write};
    use std::process::Stdio;
    let host = tempfile::tempdir()?;
    let mut roots = tempfile::tempfile()?;
    writeln!(roots, "{start}\n{end}")?;
    roots.rewind()?;
    let pack = tempfile::tempfile()?;
    let output = git_output(
        command(repo)
            .args(["pack-objects", "--stdout", "--revs"])
            .stdin(Stdio::from(roots)),
        Some(&pack),
    )?;
    ensure!(output.status.success(), "export inspection objects failed");
    let format = if start.len() == 64 { "sha256" } else { "sha1" };
    let initialized = git_output(
        command(host.path()).env_remove("GIT_WORK_TREE").args([
            "init",
            "--bare",
            "--template=",
            &format!("--object-format={format}"),
        ]),
        None,
    )?;
    ensure!(
        initialized.status.success(),
        "initialize verification repository failed"
    );
    let mut pack = pack;
    pack.rewind()?;
    let imported = git_output(
        command(host.path())
            .args(["index-pack", "--strict", "--stdin"])
            .stdin(Stdio::from(pack)),
        None,
    )?;
    ensure!(
        imported.status.success(),
        "inspection object graph corrupted"
    );
    git(
        host.path(),
        &[
            "fsck",
            "--strict",
            "--no-reflogs",
            "--no-dangling",
            start,
            end,
        ],
    )?;
    Ok(host)
}

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_output(command(repo).args(args), None)?;
    ensure!(
        output.status.success(),
        "git {} in {}: {}",
        args.join(" "),
        repo.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

/// [`git`] with `input` on its standard input, from a file so that a large
/// input cannot deadlock against Git's output.
fn git_with_input(repo: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    use std::io::{Seek, Write};
    let mut stdin = tempfile::tempfile()?;
    stdin.write_all(input)?;
    stdin.rewind()?;
    let output = git_output(
        command(repo).args(args).stdin(std::process::Stdio::from(stdin)),
        None,
    )?;
    ensure!(
        output.status.success(),
        "git {} in {}: {}",
        args.join(" "),
        repo.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn text(repo: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(repo, args)?).into_owned())
}

fn repo_path(workspace: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative.components().all(|c| matches!(c, Component::Normal(_))),
        "invalid session repository path"
    );
    let path = dunce::canonicalize(workspace.join(relative))?;
    ensure!(
        path.starts_with(workspace),
        "session repository escaped its workspace"
    );
    // Never let Git walk up to a parent repository after this member loses
    // its metadata; that would capture the wrong worktree and overwrite refs.
    ensure!(
        path.join(".git").exists(),
        "session repository metadata disappeared"
    );
    Ok(path)
}

/// Every repository in `workspace`. `stop` ends the walk early (the caller
/// was told to stop; what was found so far is returned).
fn discover(workspace: &Path, stop: &(dyn Fn() -> bool + Sync)) -> Vec<PathBuf> {
    // The supplied mount is the session's own branch. Do not walk upward
    // from it and accidentally select a host workspace outside that branch.
    let mut paths = ah_core::workspace::enumerate_repos(workspace);
    if workspace.join(".git").exists() {
        paths.push(workspace.to_path_buf());
    }
    paths.retain(|p| p.join(".git").exists());
    paths = paths
        .into_iter()
        .filter_map(|p| dunce::canonicalize(p).ok())
        .filter(|p| p.starts_with(workspace))
        .collect();
    paths.sort();
    paths.dedup();
    // Follow repository boundaries within the workspace set, including
    // submodules and untracked nested checkouts. Git enumerates these without
    // walking ignored build outputs, and none becomes an added gitlink. Each
    // level of nesting is listed in parallel: a workspace of hundreds of
    // repositories spends minutes here when they are listed one by one.
    let mut known = paths.iter().cloned().collect::<std::collections::HashSet<_>>();
    let mut frontier = paths.clone();
    while !frontier.is_empty() && !stop() {
        let found = in_parallel(frontier.len(), |index| {
            if stop() {
                return Vec::new();
            }
            nested_repositories(&frontier[index], workspace)
        });
        frontier = found.into_iter().flatten().filter(|path| known.insert(path.clone())).collect();
        paths.extend(frontier.iter().cloned());
    }
    paths.sort();
    paths
}

/// The repositories nested directly in `repo` (its submodules and its
/// untracked nested checkouts) that lie inside `workspace`.
fn nested_repositories(repo: &Path, workspace: &Path) -> Vec<PathBuf> {
    let untracked =
        text(repo, &["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
    let staged = text(repo, &["ls-files", "--stage", "-z"]).unwrap_or_default();
    let nested = untracked.split('\0').filter(|path| path.ends_with('/')).chain(
        staged.split('\0').filter_map(|entry| {
            entry
                .strip_prefix("160000 ")
                .and_then(|entry| entry.split_once('\t').map(|(_, path)| path))
        }),
    );
    nested
        .map(|path| repo.join(path))
        .filter(|path| path.join(".git").exists())
        .filter_map(|path| dunce::canonicalize(path).ok())
        .filter(|path| path.starts_with(workspace))
        .collect()
}

/// At most this many repositories are inspected at once. Each inspection is a
/// few Git children and file reads, bound by I/O more than CPU, so a handful
/// of workers hides most of the latency without flooding a host that is
/// building at the same time.
const CAPTURE_WORKERS: usize = 8;

/// `work(index)` for every index below `count`, on up to [`CAPTURE_WORKERS`]
/// threads (the calling thread among them), returned in index order. A single
/// item runs on the calling thread alone, so its thread-local state (and the
/// tests' thread-local hooks) behave as in a serial loop. Every thread enters
/// the caller's tracing span, so what the work logs stays attributed to it.
fn in_parallel<R: Send>(count: usize, work: impl Fn(usize) -> R + Sync) -> Vec<R> {
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(CAPTURE_WORKERS)
        .min(count);
    if workers <= 1 {
        return (0..count).map(work).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = (0..count)
        .map(|_| std::sync::Mutex::new(None))
        .collect::<Vec<std::sync::Mutex<Option<R>>>>();
    let span = tracing::Span::current();
    let run = || {
        let _entered = span.enter();
        loop {
            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if index >= count {
                break;
            }
            let value = work(index);
            *results[index].lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
        }
    };
    // A panicking worker re-raises its panic here, when the scope joins it.
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(run);
        }
        run();
    });
    results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .expect("every index below the count was claimed and ran")
        })
        .collect()
}

/// Capture before work starts; a launcher registering the same session again
/// keeps the original baseline. A copied manifest from another branch does not.
/// Production launches go through [`capture_launch_until`] with their own flag.
#[cfg(test)]
fn capture_start(workspace: &Path, session_id: &str) -> Result<Inspection> {
    capture_launch(workspace, session_id, &Launch::default())
}

/// [`capture_start`], for a launch that may stop waiting for it: once
/// `launched` is set the agent may be running, and every repository whose
/// capture finishes from then on is marked [`Repository::after_launch`].
/// Launches go through [`capture_launch_until`]; tests call this.
#[cfg(test)]
fn capture_launch(workspace: &Path, session_id: &str, launched: &Launch) -> Result<Inspection> {
    capture_launch_until(workspace, session_id, launched, Abandon::default())
}

/// [`capture_launch`] that stops, failing with [`Abandoned`], once `abandon`
/// is set: a partial launch baseline is never published.
fn capture_launch_until(
    workspace: &Path,
    session_id: &str,
    launched: &Launch,
    abandon: Abandon,
) -> Result<Inspection> {
    let workspace = dunce::canonicalize(workspace)?;
    // Commits made before this moment are never the session's.
    let started_at = ah_badge_attribution::unix_now();
    let started = std::time::Instant::now();
    let paths = discover(&workspace, &|| abandon.is_set());
    abandon.check()?;
    // Discovery lists every repository's untracked files; on a workspace of
    // hundreds of repositories it was the launch's longest silent phase.
    tracing::info!(
        workspace = %workspace.display(),
        session_id,
        repositories = paths.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "found the session's Git repositories"
    );
    let found = in_parallel(paths.len(), |index| -> Result<Option<Repository>> {
        abandon.check()?;
        let path = &paths[index];
        // Read after the agent may have started, the launch HEAD and ref tips
        // can already hold the agent's commits.
        let after_launch = launched.started();
        let relative = path.strip_prefix(&workspace)?.to_path_buf();
        if repo_path(&workspace, &relative).is_err() {
            return Ok(None);
        }
        let head = match git_output(
            command(path).args(["rev-parse", "--verify", "--quiet", "HEAD"]),
            None,
        ) {
            Ok(head) => head,
            Err(error) => {
                tracing::warn!(%error, "unavailable repository at launch");
                return Ok(None);
            }
        };
        let head = if head.status.success() {
            Some(String::from_utf8(head.stdout)?.trim().to_owned())
        } else {
            None
        };
        // The history that already existed: never the session's commits.
        let start_tips = ah_badge_attribution::git::ref_tips(path).unwrap_or_else(|error| {
            tracing::debug!(%error, "no launch ref tips for badge attribution");
            Vec::new()
        });
        Ok(Some(Repository {
            path: relative,
            head,
            start: String::new(),
            end: None,
            capture_error: None,
            stat: None,
            end_head: None,
            start_tips,
            at_launch: true,
            after_launch,
        }))
    });
    let mut repositories = Vec::with_capacity(found.len());
    for repository in found {
        repositories.extend(repository?);
    }
    let inspection = Inspection {
        workspace: workspace.clone(),
        repositories,
        session_id: session_id.to_owned(),
        finalized: false,
        retained: false,
        started_at,
        pending_owner: None,
        baseline_error: None,
        abandon,
    };
    capture_baseline(inspection, BASELINE_PROGRESS_INTERVAL, launched)
}

/// Capture every repository's launch baseline, dropping the ones that cannot
/// be captured. Repositories are captured [`in_parallel`]. The launch may be
/// waiting for this, so it says that it runs and, from a reporter thread, how
/// far it got every `interval` until it finishes: an operator must be able to
/// tell a long capture from a hang even while one large repository is being
/// hashed. A repository whose capture finishes once `launched` is set is marked
/// [`Repository::after_launch`].
fn capture_baseline(
    mut inspection: Inspection,
    interval: std::time::Duration,
    launched: &Launch,
) -> Result<Inspection> {
    let total = inspection.repositories.len();
    let started = std::time::Instant::now();
    tracing::info!(
        workspace = %inspection.workspace.display(),
        session_id = %inspection.session_id,
        repositories = total,
        "capturing the session's Git baseline"
    );
    /// What the reporter says: repositories finished, files hashed and
    /// reused by them, and the repositories being captured right now.
    #[derive(Default)]
    struct Progress {
        captured: usize,
        hashed: usize,
        reused: usize,
        running: std::collections::BTreeSet<usize>,
    }
    let progress = std::sync::Mutex::new(Progress::default());
    let lock = || progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let captured = std::thread::scope(|scope| {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let span = tracing::Span::current();
        let shared = &inspection;
        let lock = &lock;
        scope.spawn(move || {
            let _entered = span.enter();
            // Dropping `stop` (also when the capture unwinds) ends the loop.
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(interval)
            {
                let (captured, hashed, reused, current) = {
                    let progress = lock();
                    (
                        progress.captured,
                        progress.hashed,
                        progress.reused,
                        progress.running.first().copied(),
                    )
                };
                let Some(repository) = current.and_then(|index| shared.repositories.get(index))
                else {
                    continue;
                };
                tracing::info!(
                    session_id = %shared.session_id,
                    captured,
                    repositories = total,
                    current = %repository.path.display(),
                    hashed_files = hashed,
                    reused_files = reused,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "still capturing the session's Git baseline"
                );
                #[cfg(test)]
                BASELINE_REPORTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let captured = in_parallel(total, |index| {
            {
                let mut progress = lock();
                progress.running.insert(index);
                #[cfg(test)]
                MOST_CAPTURES_AT_ONCE
                    .fetch_max(progress.running.len(), std::sync::atomic::Ordering::SeqCst);
            }
            // Once the agent may be running, the user's index is
            // agent-writable: it is trusted only if it predates the agent.
            let agent_start = launched.agent_start();
            let result =
                shared.abandon.check().and_then(|()| shared.capture_with(index, agent_start));
            let after_launch = launched.started();
            let mut progress = lock();
            progress.running.remove(&index);
            progress.captured += 1;
            match result {
                Ok(captured) => {
                    progress.hashed += captured.hashed;
                    progress.reused += captured.reused;
                    let mut repository = shared.repositories[index].clone();
                    repository.start = captured.tree;
                    repository.stat = captured.stat;
                    repository.after_launch |= after_launch;
                    Some(repository)
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        path = %shared.repositories[index].path.display(),
                        "skipping unavailable session repository baseline"
                    );
                    None
                }
            }
        });
        drop(stop);
        captured
    });
    // A repository dropped because the capture was abandoned is not one that
    // cannot be captured: the baseline is incomplete, and is never published.
    if inspection.abandon.is_set() {
        tracing::warn!(
            session_id = %inspection.session_id,
            repositories = total,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "abandoned the session's Git baseline: the session's end stopped waiting for it"
        );
        return Err(Abandoned.into());
    }
    let valid = captured.into_iter().flatten().collect::<Vec<_>>();
    let after_launch = valid.iter().filter(|repository| repository.after_launch).count();
    let (hashed, reused) = {
        let progress = lock();
        (progress.hashed, progress.reused)
    };
    tracing::info!(
        session_id = %inspection.session_id,
        repositories = valid.len(),
        after_launch,
        hashed_files = hashed,
        reused_files = reused,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "captured the session's Git baseline"
    );
    inspection.repositories = valid;
    Ok(inspection)
}

/// How many of the slowest repositories the end names in its log.
const SLOWEST_REPORTED: usize = 5;

/// How often a running launch capture reports its progress.
const BASELINE_PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Load only the authoritative host store. Workspace manifests are never read.
pub(crate) async fn load(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    session_id: &str,
) -> Result<Option<Inspection>> {
    store
        .inspection_load(session_id)
        .await?
        .map(|value| {
            let mut inspection: Inspection = serde_json::from_str(&value)?;
            ensure!(
                inspection.session_id == session_id,
                "inspection session mismatch"
            );
            for repo in &inspection.repositories {
                for oid in std::iter::once(&repo.start).chain(&repo.end).chain(&repo.stat) {
                    ensure!(
                        matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
                        "invalid object id"
                    );
                }
            }
            inspection.retained = true;
            Ok(inspection)
        })
        .transpose()
}

impl Inspection {
    /// Whether this baseline can be inspected ([`BaselineStatus`]).
    pub(crate) fn status(&self) -> BaselineStatus {
        if let Some(error) = &self.baseline_error {
            return BaselineStatus::Interrupted(format!(
                "the launch baseline could not be captured: {error}"
            ));
        }
        match self.pending_owner {
            None => BaselineStatus::Ready,
            Some(pid) if process_alive(pid) => BaselineStatus::Capturing,
            Some(pid) => BaselineStatus::Interrupted(format!(
                "the process capturing the launch baseline ({pid}) ended before it finished"
            )),
        }
    }

    /// Capture the end of every repository that has none yet, adding the
    /// repositories that appeared since the baseline. Repositories are
    /// captured [`in_parallel`], as the launch baseline is ("Capture cost"):
    /// one slow repository holds one worker, not the whole end. Once
    /// [`Self::abandon`] is set, every repository not captured by then carries
    /// an [`Abandoned`] capture error instead (SESSEND-AREQ1): the end records
    /// what it captured, and says what it did not.
    fn refresh(&mut self) -> Result<()> {
        let discovered = discover(&self.workspace, &|| self.abandon.is_set());
        let mut joined = Vec::new();
        for path in discovered {
            let relative = path.strip_prefix(&self.workspace)?.to_path_buf();
            if !self.repositories.iter().any(|r| r.path == relative) {
                joined.push((path, relative));
            }
        }
        // A repository that joined during the session starts from the empty
        // tree, which `mktree` writes from no input.
        let empties = in_parallel(joined.len(), |index| {
            text(&joined[index].0, &["mktree"]).ok()
        });
        for ((_, relative), empty) in joined.into_iter().zip(empties) {
            let Some(empty) = empty else {
                continue;
            };
            self.repositories.push(Repository {
                path: relative,
                head: None,
                start: empty.trim().to_owned(),
                end: None,
                capture_error: None,
                stat: None,
                end_head: None,
                start_tips: Vec::new(),
                at_launch: false,
                after_launch: false,
            });
        }
        let pending = (0..self.repositories.len())
            .filter(|index| self.repositories[*index].end.is_none())
            .collect::<Vec<_>>();
        let this = &*self;
        let captured = in_parallel(pending.len(), |at| {
            let index = pending[at];
            let started = std::time::Instant::now();
            let captured = this.abandon.check().and_then(|()| this.capture(index));
            let end_head = captured.is_ok().then(|| {
                repo_path(&this.workspace, &this.repositories[index].path)
                    .ok()
                    .and_then(|repo| ah_badge_attribution::git::head(&repo))
            });
            (captured, end_head.flatten(), started.elapsed())
        });
        let mut slowest = Vec::new();
        for (index, (captured, end_head, took)) in pending.into_iter().zip(captured) {
            let repository = &mut self.repositories[index];
            match captured {
                Ok(captured) => {
                    repository.end = Some(captured.tree);
                    repository.capture_error = None;
                    repository.end_head = end_head;
                    slowest.push((took, repository.path.clone()));
                }
                Err(error) if is_abandoned(&error) => {
                    repository.capture_error = Some(format!("{Abandoned}"));
                }
                Err(error) => {
                    repository.capture_error = Some(format!("{error:#}"));
                }
            }
        }
        // Which repositories cost the end its time, for an operator tuning a
        // workspace (or the end bound) to fit.
        slowest.sort_by(|a, b| b.0.cmp(&a.0));
        slowest.truncate(SLOWEST_REPORTED);
        if !slowest.is_empty() {
            tracing::info!(
                session_id = %self.session_id,
                slowest = %slowest
                    .iter()
                    .map(|(took, path)| format!("{} ({} ms)", path.display(), took.as_millis()))
                    .collect::<Vec<_>>()
                    .join(", "),
                "the slowest repositories of the session's final Git state"
            );
        }
        Ok(())
    }

    /// The repositories whose ends [`Self::refresh`] abandoned, by path.
    pub(crate) fn abandoned_paths(&self) -> Vec<PathBuf> {
        let abandoned = Abandoned.to_string();
        self.repositories
            .iter()
            .filter(|repository| {
                repository.end.is_none()
                    && repository.capture_error.as_deref() == Some(abandoned.as_str())
            })
            .map(|repository| repository.path.clone())
            .collect()
    }

    /// Pin every captured endpoint with a private ref
    /// ([`ah_local_db::session_git_state::endpoint_ref`]): one `update-ref
    /// --stdin` per repository, the repositories [`in_parallel`]. The refs
    /// are named per repository, so linked worktrees of one repository, which
    /// share a ref store, never pin the same ref.
    ///
    /// A repository that cannot be pinned is logged and skipped: it reads
    /// later as unavailable, never as an empty diff, and the others are still
    /// pinned (EXIT2: one ref lock must not fail the whole end). Stops with
    /// [`Abandoned`] once [`Self::abandon`] is set.
    fn pin(&self) -> Result<()> {
        let pinned = in_parallel(self.repositories.len(), |index| -> Result<bool> {
            let repository = &self.repositories[index];
            if repository.capture_error.is_some() {
                return Ok(false);
            }
            self.abandon.check()?;
            let repo = repo_path(&self.workspace, &repository.path)?;
            // The fingerprint blob is pinned like the trees, so garbage
            // collection keeps it for as long as the session's record.
            let mut updates = String::new();
            for (endpoint, oid) in [
                ("start", Some(&repository.start)),
                ("end", repository.end.as_ref()),
                ("stat", repository.stat.as_ref()),
            ] {
                if let Some(oid) = oid {
                    updates.push_str(&format!(
                        "update {} {oid}\n",
                        ah_local_db::session_git_state::endpoint_ref(
                            &self.workspace,
                            &self.session_id,
                            &repository.path,
                            endpoint
                        )
                    ));
                }
            }
            git_with_input(&repo, &["update-ref", "--stdin"], updates.as_bytes())?;
            Ok(true)
        });
        let mut abandoned = false;
        let mut done = 0;
        let mut failed = 0;
        for (repository, result) in self.repositories.iter().zip(pinned) {
            match result {
                Ok(pinned) => done += usize::from(pinned),
                Err(error) if is_abandoned(&error) => abandoned = true,
                Err(error) => {
                    failed += 1;
                    tracing::warn!(
                        session_id = %self.session_id,
                        path = %repository.path.display(),
                        error = %format!("{error:#}"),
                        "could not pin a repository's Git objects; it reads as unavailable"
                    );
                }
            }
        }
        if failed > 0 {
            tracing::warn!(
                session_id = %self.session_id,
                pinned = done,
                failed,
                repositories = self.repositories.len(),
                "pinned the session's Git objects except in the repositories that failed"
            );
        }
        if abandoned {
            tracing::warn!(
                session_id = %self.session_id,
                pinned = done,
                repositories = self.repositories.len(),
                "stopped pinning the session's Git objects at the session's end bound"
            );
            return Err(Abandoned.into());
        }
        Ok(())
    }

    fn verify_refs(&self) -> Result<()> {
        if !self.retained {
            return Ok(());
        }
        for repository in &self.repositories {
            if repository.capture_error.is_some() {
                continue;
            }
            // A vanished live member is recorded by refresh as a capture
            // failure; keep that more precise error rather than a ref error.
            if !self.finalized && repo_path(&self.workspace, &repository.path).is_err() {
                continue;
            }
            let checked = (|| -> Result<()> {
                let repo = repo_path(&self.workspace, &repository.path)?;
                for (endpoint, oid) in [
                    ("start", Some(&repository.start)),
                    ("end", repository.end.as_ref()),
                ] {
                    if let Some(oid) = oid {
                        // A session recorded before refs were named per
                        // repository has its refs under the shared name.
                        let actual = [
                            ah_local_db::session_git_state::endpoint_ref(
                                &self.workspace,
                                &self.session_id,
                                &repository.path,
                                endpoint,
                            ),
                            ah_local_db::session_git_state::legacy_endpoint_ref(
                                &self.workspace,
                                &self.session_id,
                                endpoint,
                            ),
                        ]
                        .iter()
                        .find_map(|name| text(&repo, &["rev-parse", "--verify", name]).ok())
                        .context("inspection ref missing")?;
                        ensure!(actual.trim() == oid, "inspection ref target changed");
                    }
                }
                Ok(())
            })();
            if let Err(error) = checked {
                tracing::warn!(%error, "inspection ref verification failed");
                return Err(IncompleteInspection::Unavailable(repository.path.clone()).into());
            }
        }
        Ok(())
    }

    fn exclusions(&self, repository: &Repository) -> Vec<String> {
        let mut exclusions = Vec::new();
        for child in &self.repositories {
            if child.path != repository.path {
                if let Ok(relative) = child.path.strip_prefix(&repository.path) {
                    exclusions.push(format!(
                        ":(exclude,literal){}",
                        relative.to_string_lossy().replace('\\', "/")
                    ));
                }
            }
        }
        exclusions
    }

    /// Capture one repository's working tree as a tree object. A file is
    /// hashed only when no host-trusted record says what its current bytes
    /// are: this process's recent captures, the fingerprints recorded with the
    /// launch baseline, or, at launch only, the user's index stat data.
    fn capture(&self, index: usize) -> Result<Captured> {
        self.capture_with(index, None)
    }

    /// [`Self::capture`] for a launch whose agent may have started at
    /// `agent_start`. The user's index is then agent-writable, so a launch
    /// capture takes blobs from it only when the index file last changed
    /// before the agent could start, and did not change while it was listed
    /// ([`IndexStamp::predates`]); otherwise it re-reads every file. Before
    /// AH-IDLE-CPU every after-launch capture re-read every file, which on a
    /// workspace of hundreds of repositories (where discovery alone outlasts
    /// the launch wait) re-hashed all 349 k files and kept the wrapper busy
    /// for minutes after the agent's first reply.
    fn capture_with(
        &self,
        index: usize,
        agent_start: Option<std::time::SystemTime>,
    ) -> Result<Captured> {
        use std::io::{Read, Seek, Write};
        use std::process::Stdio;

        let repository = &self.repositories[index];
        let repo = repo_path(&self.workspace, &repository.path)?;
        #[cfg(test)]
        held_capture(&self.workspace, &|| self.abandon.is_set());
        self.abandon.check()?;
        // Only the launch capture may start from the user's index, because the
        // agent has not run yet. Every later capture treats the index as
        // agent-written and relies on host-owned fingerprints alone.
        let launch = repository.start.is_empty();
        let recent = {
            let mut caches = cache_lock(stat_caches())?;
            caches.retain(|_, (time, _)| time.elapsed() < std::time::Duration::from_secs(60));
            caches.remove(&repo).map(|(_, entries)| entries)
        };
        // How many launch fingerprints the reuse table holds, when it holds
        // exactly the launch's (the unchanged end below).
        let mut launch_fingerprints = None;
        let mut cached = match (recent, &repository.stat) {
            (Some(entries), _) => entries,
            (None, Some(stat)) => match load_fingerprints(&repo, stat) {
                Ok(fingerprints) => {
                    launch_fingerprints = Some(fingerprints.len());
                    fingerprints
                }
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        path = ?repository.path,
                        "launch fingerprints unavailable; re-reading every file"
                    );
                    StatCache::new()
                }
            },
            (None, None) => StatCache::new(),
        };
        let mut next_cache = StatCache::new();
        let temporary = tempfile::tempdir()?;
        let index = temporary.path().join("index");
        let run = |args: &[&str], input: &[u8]| -> Result<String> {
            // File-backed stdin avoids a pipe deadlock when a batch's output
            // fills stdout before Git finishes consuming its input.
            let mut stdin = tempfile::tempfile()?;
            stdin.write_all(input)?;
            stdin.rewind()?;
            let output = git_output(
                command(&repo)
                    .env("GIT_INDEX_FILE", &index)
                    .args(args)
                    .stdin(Stdio::from(stdin)),
                None,
            )?;
            ensure!(
                output.status.success(),
                "git snapshot in {}: {}",
                repo.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(String::from_utf8(output.stdout)?)
        };
        // Read the tracked set through Git so split indexes resolve relative to
        // their real directory. Rebuilding from empty discards assume-unchanged,
        // skip-worktree and stat-cache flags without touching the user's index.
        let mut args = vec![
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ];
        let exclusions = self.exclusions(repository);
        args.extend(exclusions.iter().map(String::as_str));
        let mut paths = text(&repo, &args)?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        // An index-less checkout still has tracked paths in HEAD.
        let real_index = text(
            &repo,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        let real_index = PathBuf::from(real_index.trim());
        let index_exists = real_index.exists();
        if !index_exists {
            if let Ok(tracked) = text(&repo, &["ls-tree", "-r", "--name-only", "-z", "HEAD"]) {
                paths.extend(tracked.split('\0').filter(|p| !p.is_empty()).map(str::to_owned));
            }
        }
        // core.filemode=false (notably Windows) means the index, rather than
        // filesystem permission bits, is authoritative for executable modes.
        // The same listing carries the index stat data a launch may reuse.
        // Stamp the index before listing it: entries are racy relative to the
        // version that was listed, and a version Git writes meanwhile (a
        // concurrent `git status` refresh) is never older than this stamp,
        // while a later stamp could trust an entry the listed version had
        // not yet smudged.
        let stamp = if launch && index_exists {
            index_stamp(&real_index)
                .filter(|stamp| agent_start.is_none_or(|start| stamp.predates(start)))
        } else {
            None
        };
        let listing = if index_exists {
            text(&repo, &["ls-files", "--stage", "--debug", "-z"])?
        } else {
            text(&repo, &["ls-tree", "-r", "-z", "HEAD"]).unwrap_or_default()
        };
        #[cfg(test)]
        if let Some(hook) = INDEX_LISTED.with(std::cell::Cell::get) {
            hook(&real_index);
        }
        // Once the agent may be running it can rewrite the index while it is
        // listed: the listing is trusted only if the index is still the one
        // stamped before it.
        let written = stamp
            .filter(|stamp| agent_start.is_none() || index_stamp(&real_index) == Some(*stamp))
            .map(|stamp| stamp.written);
        let (index_modes, index_entries) = if index_exists {
            parse_index_listing(&listing)
        } else {
            let modes = listing
                .split('\0')
                .filter_map(|entry| {
                    let (metadata, path) = entry.split_once('\t')?;
                    Some((path, metadata.split_once(' ')?.0))
                })
                .collect();
            (modes, std::collections::HashMap::new())
        };
        let trust_file_mode = text(&repo, &["config", "--bool", "core.filemode"])
            .map_or(true, |value| value.trim() != "false");
        let mut start_entries = None;
        if !repository.start.is_empty() {
            let tracked = text(
                &repo,
                &["ls-tree", "-r", "--name-only", "-z", &repository.start],
            )?;
            let before = paths.len();
            paths.extend(tracked.split('\0').filter(|p| !p.is_empty()).map(str::to_owned));
            start_entries = Some(paths.len() - before);
        }
        paths.sort();
        paths.dedup();
        run(&["read-tree", "--empty"], &[])?;
        let mut attribute_input = paths.join("\0").into_bytes();
        attribute_input.push(0);
        let attributes = if paths.is_empty() {
            String::new()
        } else {
            run(
                &[
                    "check-attr",
                    "--stdin",
                    "-z",
                    "filter",
                    "working-tree-encoding",
                ],
                &attribute_input,
            )?
        };
        let fields = attributes.split('\0').collect::<Vec<_>>();
        let attributed = |name: &str| {
            fields
                .chunks(3)
                .filter(|entry| {
                    entry.len() == 3
                        && entry[1] == name
                        && !matches!(entry[2], "unspecified" | "unset")
                })
                .map(|entry| (entry[0].to_owned(), entry[2]))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let filtered = attributed("filter");
        let encoded = attributed("working-tree-encoding");
        let lfs_paths = filtered
            .iter()
            .filter(|(_, driver)| **driver == "lfs")
            .map(|(path, _)| path.clone())
            .collect::<std::collections::HashSet<_>>();
        if let Some(written) = written {
            // Seed the reuse table with index entries whose stat data still
            // describes the file. The index records the blob of the file
            // after Git's checkin conversion, while capture records the
            // bytes unconverted, so clean filters and working-tree encodings
            // are never seeded. Git's remaining checkin conversions (line
            // endings and `ident`) only ever shrink content, so an index blob
            // exactly the file's size holds exactly its bytes.
            let mut seeds = Vec::new();
            for path in &paths {
                if cached.contains_key(path)
                    || filtered.contains_key(path)
                    || encoded.contains_key(path)
                {
                    continue;
                }
                let Some(entry) = index_entries.get(path.as_str()) else {
                    continue;
                };
                let Ok(metadata) = fs::symlink_metadata(repo.join(path)) else {
                    continue;
                };
                if !index_matches(entry, &metadata, written) {
                    continue;
                }
                let indexed_mode = index_modes.get(path.as_str());
                let Some(signature) = fingerprint(&metadata, false, indexed_mode, trust_file_mode)
                else {
                    continue;
                };
                seeds.push((
                    path.clone(),
                    entry.oid.as_str(),
                    metadata.len(),
                    CachedBlob {
                        fingerprint: signature,
                        oid: entry.oid.clone(),
                        mode: file_mode(&metadata, trust_file_mode, indexed_mode).to_owned(),
                    },
                ));
            }
            if !seeds.is_empty() {
                let mut objects = String::new();
                for (_, oid, _, _) in &seeds {
                    objects.push_str(oid);
                    objects.push('\n');
                }
                let sizes = run(
                    &[
                        "cat-file",
                        "--batch-check=%(objectname) %(objecttype) %(objectsize)",
                    ],
                    objects.as_bytes(),
                )?;
                let sizes = sizes.lines().collect::<Vec<_>>();
                ensure!(sizes.len() == seeds.len(), "incomplete Git size batch");
                for ((path, oid, size, blob), line) in seeds.into_iter().zip(sizes) {
                    if line == format!("{oid} blob {size}") {
                        cached.insert(path, blob);
                    }
                }
            }
        }
        let mut reused = 0;
        let mut entries = Vec::new();
        let mut pending = Vec::new();
        let mut hash_paths = String::new();
        for path in paths {
            // Checked per file: one large repository can take minutes.
            self.abandon.check()?;
            let relative = repository.path.join(&path);
            if relative.ancestors().any(|ancestor| {
                ancestor.file_name().is_some_and(|name| name == "session-git")
                    && ancestor.parent().and_then(Path::file_name).is_some_and(|name| name == ".ah")
            }) || self.repositories.iter().any(|child| {
                child.path != repository.path
                    && child.path.starts_with(&repository.path)
                    && relative.starts_with(&child.path)
            }) {
                continue;
            }
            let full = repo.join(&path);
            let metadata = match fs::symlink_metadata(&full) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if metadata.is_dir() {
                continue;
            }
            let signature = if metadata.is_file() {
                fingerprint(
                    &metadata,
                    lfs_paths.contains(&path),
                    index_modes.get(path.as_str()),
                    trust_file_mode,
                )
            } else {
                None
            };
            if let Some(previous) = cached.get(&path) {
                if signature.as_ref() == Some(&previous.fingerprint) {
                    entries.extend_from_slice(
                        format!("{} {}\t{path}\0", previous.mode, previous.oid).as_bytes(),
                    );
                    next_cache.insert(path, previous.clone());
                    reused += 1;
                    continue;
                }
            }
            // Stable host-owned inputs prevent a worktree symlink swap from
            // redirecting the later batch. No full LFS bytes reach this spool.
            let object_path = temporary.path().join(format!("blob-{}", pending.len()));
            let mode = if metadata.file_type().is_symlink() {
                let target = fs::read_link(&full)?;
                fs::write(&object_path, target.as_os_str().as_encoded_bytes())?;
                "120000"
            } else {
                ensure!(
                    metadata.is_file(),
                    "unsupported snapshot file {}",
                    full.display()
                );
                ensure!(
                    dunce::canonicalize(&full)?.starts_with(&repo),
                    "snapshot file escaped repository"
                );
                let mut options = fs::OpenOptions::new();
                options.read(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                }
                let mut file = options.open(&full)?;
                ensure!(
                    file.metadata()?.is_file(),
                    "snapshot input stopped being a regular file"
                );
                if lfs_paths.contains(&path) {
                    let mut prefix = Vec::new();
                    Read::by_ref(&mut file).take(1025).read_to_end(&mut prefix)?;
                    if valid_lfs_pointer(&prefix) {
                        fs::write(&object_path, &prefix)?;
                    } else {
                        file.rewind()?;
                        let mut digest = Sha256::new();
                        let mut size = 0u64;
                        let mut buffer = [0; 65536];
                        loop {
                            let count = file.read(&mut buffer)?;
                            if count == 0 {
                                break;
                            }
                            digest.update(&buffer[..count]);
                            size += count as u64;
                        }
                        fs::write(
                            &object_path,
                            format!(
                                "version https://git-lfs.github.com/spec/v1\noid sha256:{:x}\nsize {size}\n",
                                digest.finalize()
                            ),
                        )?;
                    }
                } else {
                    std::io::copy(&mut file, &mut fs::File::create(&object_path)?)?;
                }
                file_mode(&metadata, trust_file_mode, index_modes.get(path.as_str()))
            };
            // Temp paths have no user-controlled line breaks. JSON's ASCII
            // escapes are also Git's quoted --stdin-paths format here.
            hash_paths.push_str(&serde_json::to_string(&object_path)?);
            hash_paths.push('\n');
            // Changes while reading are never cached. Subsequent captures must
            // re-read instead of reusing a blob with mismatched metadata.
            let signature = signature.filter(|value| {
                fs::symlink_metadata(&full)
                    .ok()
                    .and_then(|meta| {
                        fingerprint(
                            &meta,
                            lfs_paths.contains(&path),
                            index_modes.get(path.as_str()),
                            trust_file_mode,
                        )
                    })
                    .as_ref()
                    == Some(value)
            });
            pending.push((mode.to_owned(), path, signature));
        }
        self.abandon.check()?;
        let hashes = if pending.is_empty() {
            String::new()
        } else {
            run(
                &["hash-object", "-w", "--no-filters", "--stdin-paths"],
                hash_paths.as_bytes(),
            )?
        };
        let hashes = hashes.lines().collect::<Vec<_>>();
        ensure!(hashes.len() == pending.len(), "incomplete Git hash batch");
        for ((mode, path, signature), oid) in pending.iter().zip(hashes) {
            entries.extend_from_slice(format!("{mode} {oid}\t{path}\0").as_bytes());
            if let Some(signature) = signature {
                next_cache.insert(
                    path.clone(),
                    CachedBlob {
                        fingerprint: signature.clone(),
                        oid: oid.to_string(),
                        mode: mode.clone(),
                    },
                );
            }
        }
        #[cfg(test)]
        HASHED_FILES.with(|count| count.set(pending.len()));
        // An end in which every file is one the launch fingerprinted, unchanged,
        // and every file of the launch tree is still there, is the launch tree:
        // the fingerprints hold exactly the entries the launch wrote it from
        // (each with its mode and blob), and nothing else was found. Most
        // repositories of a large workspace end like this, and writing their
        // index and tree again is most of what their end costs.
        let unchanged = !launch
            && pending.is_empty()
            && launch_fingerprints.is_some_and(|fingerprinted| {
                reused == fingerprinted && start_entries == Some(fingerprinted)
            });
        #[cfg(test)]
        if unchanged {
            UNCHANGED_ENDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(repo.clone());
        }
        let tree = if unchanged {
            repository.start.clone()
        } else {
            run(&["update-index", "-z", "--index-info"], &entries)?;
            run(&["write-tree"], &[])?.trim().to_owned()
        };
        // The launch fingerprints outlive this process, so a later capture,
        // in whichever process records the end, re-reads only what changed.
        let stat = if launch && !next_cache.is_empty() {
            let fingerprints = next_cache
                .iter()
                .map(|(path, blob)| (path.clone(), blob.clone()))
                .collect::<Fingerprints>();
            Some(
                run(
                    &["hash-object", "-w", "--no-filters", "--stdin"],
                    &serde_json::to_vec(&fingerprints)?,
                )?
                .trim()
                .to_owned(),
            )
        } else {
            None
        };
        let hashed = pending.len();
        let mut caches = cache_lock(stat_caches())?;
        if caches.len() >= 8 {
            caches.clear();
        }
        caches.insert(repo, (std::time::Instant::now(), next_cache));
        Ok(Captured {
            tree,
            stat,
            hashed,
            reused,
        })
    }

    /// A live session's changes, from the session's one capture: a running
    /// capture is joined, none running starts one, and a finished one is
    /// reused as [`FinishedCapture::reusable`] allows. Waits at most
    /// `deadline`, then answers [`CaptureInProgress`] and leaves the capture
    /// running for a retry. Only the short lookup holds the process-wide map
    /// lock; Git work serializes solely with this session's requests.
    fn live_diff(&self, workspace: &Path, deadline: std::time::Duration) -> Result<Diff> {
        let deadline = std::time::Instant::now() + deadline;
        let entry = live_capture(&self.workspace, &self.session_id)?;
        let mut slot = cache_lock(&entry.slot)?;
        let arrived = slot.finished;
        loop {
            if let Some(last) = slot.last.as_mut() {
                if last.number > arrived || last.reusable() {
                    last.collected = true;
                    return last.outcome.clone().map_err(anyhow::Error::from);
                }
            }
            if !slot.running {
                slot.running = true;
                if let Err(error) = self.spawn_live_capture(&entry, workspace) {
                    slot.running = false;
                    return Err(error);
                }
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(CaptureInProgress::now().into());
            }
            slot = entry
                .done
                .wait_timeout(slot, remaining)
                .map_err(|_| anyhow::anyhow!("inspection cache poisoned"))?
                .0;
        }
    }

    /// Run one live capture on its own thread and publish its outcome to
    /// `entry`, waking every request waiting for it. The caller has marked
    /// the slot running and holds its lock, which this thread takes only to
    /// publish.
    fn spawn_live_capture(
        &self,
        entry: &std::sync::Arc<LiveCapture>,
        workspace: &Path,
    ) -> Result<()> {
        let entry = std::sync::Arc::clone(entry);
        let inspection = self.clone();
        let workspace = workspace.to_path_buf();
        std::thread::Builder::new()
            .name("ah-session-capture".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    test_capture_delay();
                    let mut inspection = inspection;
                    inspection.retained = false;
                    inspection.refresh()?;
                    inspection.finalized = true;
                    inspection.diff(&workspace, true)
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("session capture panicked")));
                if let Err(error) = &outcome {
                    tracing::debug!(error = %format!("{error:#}"), "live session capture failed");
                }
                let mut slot = entry.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.running = false;
                slot.finished += 1;
                slot.last = Some(FinishedCapture {
                    at: std::time::Instant::now(),
                    number: slot.finished,
                    outcome: outcome.map_err(CaptureFailure::from),
                    collected: false,
                });
                drop(slot);
                entry.done.notify_all();
            })
            .context("start the session capture")?;
        Ok(())
    }

    pub(crate) fn diff(&self, workspace: &Path, terminal: bool) -> Result<Diff> {
        ensure!(
            self.workspace == dunce::canonicalize(workspace)?,
            "session baseline belongs to a different workspace"
        );
        if !terminal {
            self.verify_refs()?;
            // A relayed read is answered at once; the hub retries (PLB-AREQ7).
            let deadline = if is_relayed() {
                std::time::Duration::ZERO
            } else {
                answer_deadline()
            };
            return self.live_diff(workspace, deadline);
        }
        if !self.finalized {
            return Err(IncompleteInspection::Unfinalized.into());
        }
        for repository in &self.repositories {
            if let Some(error) = &repository.capture_error {
                tracing::warn!(%error, path = ?repository.path, "session repository capture failed");
                return Err(IncompleteInspection::CaptureFailed(repository.path.clone()).into());
            }
            if repository.end.is_none() {
                return Err(IncompleteInspection::MissingEnd(repository.path.clone()).into());
            }
        }
        self.verify_refs()?;
        let mut result = Diff {
            diff: String::new(),
            stat: String::new(),
            files: Vec::new(),
        };
        for (index, repository) in self.repositories.iter().enumerate() {
            let per_repo = (|| -> Result<Diff> {
                let mut result = Diff {
                    diff: String::new(),
                    stat: String::new(),
                    files: Vec::new(),
                };
                let end = match &repository.end {
                    Some(end) => end.clone(),
                    None => self.capture(index)?.tree,
                };
                let repo = repo_path(&self.workspace, &repository.path)?;
                let verified = verified_repository(&repo, &repository.start, &end)?;
                let repo = verified.path();
                if end == repository.start {
                    return Ok(result);
                }
                let prefix = if repository.path.as_os_str().is_empty() {
                    String::new()
                } else {
                    format!("{}/", repository.path.to_string_lossy().replace('\\', "/"))
                };
                let source = format!("--src-prefix=a/{prefix}");
                let destination = format!("--dst-prefix=b/{prefix}");
                let common = [
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--ignore-submodules=all",
                    "--find-renames=20%",
                ];
                let exclusions = self.exclusions(repository);
                let run = |extra: &[&str]| -> Result<String> {
                    let mut args = common.to_vec();
                    args.extend_from_slice(extra);
                    args.extend([repository.start.as_str(), end.as_str(), "--", "."]);
                    args.extend(exclusions.iter().map(String::as_str));
                    text(repo, &args)
                };
                result.diff.push_str(&run(&["--binary", &source, &destination])?);
                if !prefix.is_empty() {
                    result.stat.push_str(&format!("{prefix}\n"));
                }
                result.stat.push_str(&run(&["--stat"])?);
                // NUL-delimited names preserve whitespace and avoid Git's quoted
                // path format. Join statuses and counts by the unquoted destination.
                let numstat = run(&["--numstat", "-z"])?;
                let mut counts_by_path = std::collections::HashMap::new();
                let mut records = numstat.split('\0').filter(|part| !part.is_empty());
                while let Some(record) = records.next() {
                    let mut fields = record.splitn(3, '\t');
                    let added = fields.next().context("missing additions")?;
                    let removed = fields.next().context("missing deletions")?;
                    let path = fields.next().context("missing numstat path")?;
                    let path = if path.is_empty() {
                        records.next().context("missing old numstat path")?;
                        records.next().context("missing new numstat path")?
                    } else {
                        path
                    };
                    counts_by_path.insert(path, (added, removed));
                }
                let names = run(&["--name-status", "-z"])?;
                let mut names = names.split('\0').filter(|part| !part.is_empty());
                while let Some(code) = names.next() {
                    let first = names.next().context("missing changed path")?;
                    let (path, old_path) = if code.starts_with('R') {
                        (
                            names.next().context("missing rename destination")?,
                            Some(format!("{prefix}{first}")),
                        )
                    } else {
                        (first, None)
                    };
                    let status = match code.as_bytes()[0] {
                        b'A' => "added",
                        b'D' => "deleted",
                        b'R' => "renamed",
                        b'T' => "typeChanged",
                        _ => "modified",
                    };
                    let (added, removed) =
                        counts_by_path.get(path).copied().context("changed path has no numstat")?;
                    result.files.push(SnapshotDiffFileStat {
                        path: format!("{prefix}{path}"),
                        old_path,
                        status: status.into(),
                        lines_added: if added == "-" { 0 } else { added.parse()? },
                        lines_removed: if removed == "-" { 0 } else { removed.parse()? },
                        binary: added == "-" || removed == "-",
                    });
                }
                Ok(result)
            })();
            match per_repo {
                Ok(diff) => {
                    result.diff.push_str(&diff.diff);
                    result.stat.push_str(&diff.stat);
                    result.files.extend(diff.files);
                }
                Err(error) => {
                    tracing::warn!(%error, path = ?repository.path, "session repository diff unavailable");
                    return Err(IncompleteInspection::Unavailable(repository.path.clone()).into());
                }
            }
        }
        result.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }

    /// The badge attribution events of a finalized inspection
    /// (`specs/Public-Telemetry-Badges.md` § "Session-Level Git & PR
    /// Attribution"): for every repository whose end was captured, a
    /// `SessionGitCommitAttributed` event per commit of its `start..end`
    /// range — commits reachable from its end `HEAD` but from neither its
    /// launch `HEAD` nor any ref that existed at launch, committed after the
    /// session started — and one `SessionRepoInventorySample` of its end
    /// tree. A repository that joined the workspace during the session
    /// contributes only its inventory. Repositories are identified only by
    /// blinded fingerprints; the project is the workspace root's repository
    /// when the workspace root is one.
    ///
    /// Best effort per repository: one that cannot be read is logged and
    /// skipped, and never blocks the session's finalization.
    pub(crate) fn badge_attribution(&self) -> Vec<ah_rest_api_contract::SessionEvent> {
        let timestamp = ah_badge_attribution::unix_now();
        let started_at = i64::try_from(self.started_at).ok().filter(|at| *at > 0);
        // Repositories are attributed [`in_parallel`]; their events keep the
        // repositories' order.
        let attributed = in_parallel(self.repositories.len(), |index| {
            let repository = &self.repositories[index];
            if repository.capture_error.is_some() || self.abandon.is_set() {
                return None;
            }
            let repo = repo_path(&self.workspace, &repository.path).ok()?;
            #[cfg(test)]
            held_attribution(&self.workspace, &|| self.abandon.is_set());
            let baseline = repository.at_launch.then(|| ah_badge_attribution::RangeBaseline {
                start_head: repository.head.as_deref(),
                start_tips: &repository.start_tips,
                started_at,
            });
            match ah_badge_attribution::finalize_repository(
                &self.session_id,
                &repo,
                Some(&self.workspace),
                baseline.as_ref(),
                repository.end_head.as_deref(),
                repository.end.as_deref(),
                timestamp,
            ) {
                Ok(repository_events) => Some(repository_events),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        path = ?repository.path,
                        "session repository badge attribution unavailable"
                    );
                    None
                }
            }
        });
        if self.abandon.is_set() {
            tracing::warn!(
                session_id = %self.session_id,
                attributed = attributed.iter().filter(|events| events.is_some()).count(),
                repositories = self.repositories.len(),
                "stopped attributing the session's commits at the session's end bound"
            );
        }
        attributed.into_iter().flatten().flatten().collect()
    }

    /// The merges a finalized inspection's checkout shows
    /// (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git"): for
    /// every repository whose end was captured, a
    /// `SessionPullRequestMergeObserved` event for each of `candidates` (the
    /// session owner's open requests) whose repository is one of its remotes
    /// and whose target branch (its recorded base branch, else the default
    /// branch; [`ah_badge_attribution::deciding_commit`]), as the checkout
    /// last fetched it, contains the request. A request is observed at most once, by the first
    /// repository that shows it merged.
    ///
    /// Best effort per repository, like [`Self::badge_attribution`]: one that
    /// cannot be read is logged and skipped.
    pub(crate) fn badge_merge_observations(
        &self,
        candidates: &[ah_badge_attribution::MergeCandidate],
    ) -> Vec<ah_rest_api_contract::SessionEvent> {
        let timestamp = ah_badge_attribution::unix_now();
        let mut pending: Vec<ah_badge_attribution::MergeCandidate> = candidates.to_vec();
        let mut events = Vec::new();
        for repository in &self.repositories {
            if pending.is_empty() {
                break;
            }
            if self.abandon.is_set() {
                tracing::warn!(
                    session_id = %self.session_id,
                    "stopped looking for the session's merges at the session's end bound"
                );
                break;
            }
            if repository.capture_error.is_some() {
                continue;
            }
            let Ok(repo) = repo_path(&self.workspace, &repository.path) else {
                continue;
            };
            match ah_badge_attribution::merge_observations(
                &self.session_id,
                &repo,
                &pending,
                timestamp,
            ) {
                Ok(observed) => {
                    pending.retain(|candidate| {
                        !observed.iter().any(|event| {
                            matches!(
                                event,
                                ah_rest_api_contract::SessionEvent::SessionPullRequestMergeObserved(e)
                                    if e.repo_fingerprint == candidate.repo_fingerprint.as_bytes()
                                        && e.forge_kind == candidate.forge_kind
                                        && e.pr_number == candidate.number
                            )
                        })
                    });
                    events.extend(observed);
                }
                Err(error) => tracing::warn!(
                    %error,
                    path = ?repository.path,
                    "session repository merge observation unavailable"
                ),
            }
        }
        events
    }

    /// Read the frozen end tree. Git symlink blobs are deliberately refused,
    /// matching the REST fallback's no-follow rule for live files.
    pub(crate) fn terminal_content(&self, path: &str) -> Result<Option<Vec<u8>>> {
        ensure!(
            self.finalized,
            "terminal session has no captured ending snapshot"
        );
        self.verify_refs()?;
        for repository in self.repositories.iter().rev() {
            let Some(end) = repository.end.as_ref() else {
                continue;
            };
            let Ok(relative) = Path::new(path).strip_prefix(&repository.path) else {
                continue;
            };
            ensure!(
                relative.components().all(|c| matches!(c, Component::Normal(_))),
                "invalid file path"
            );
            let Ok(repo) = repo_path(&self.workspace, &repository.path) else {
                return Ok(None);
            };
            let verified = verified_repository(&repo, &repository.start, end)?;
            let repo = verified.path();
            let relative = relative.to_str().context("file path is not UTF-8")?;
            let entry = text(repo, &["ls-tree", end, "--", relative])?;
            if !entry.starts_with("100644 ") && !entry.starts_with("100755 ") {
                return Ok(None);
            }
            return Ok(Some(git(repo, &["show", &format!("{end}:{relative}")])?));
        }
        Ok(None)
    }
}

/// Capture on the blocking pool, then atomically publish to the same store used
/// for status. No transaction spans Git work and no workspace lock is acquired.
pub async fn record_start(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    workspace: &Path,
    session_id: &str,
) -> Result<()> {
    if !start_needed(store, workspace, session_id).await? {
        return Ok(());
    }
    publish_start(
        store,
        workspace.to_path_buf(),
        session_id.to_owned(),
        std::sync::Arc::new(Launch::default()),
        None,
        Abandon::default(),
    )
    .await
}

/// Whether `session_id` still needs its launch baseline: none is stored yet
/// and the workspace exists. Removes obsolete in-workspace artifacts first.
async fn start_needed(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    workspace: &Path,
    session_id: &str,
) -> Result<bool> {
    let cleanup_workspace = workspace.to_path_buf();
    let cleanup_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || {
        ah_local_db::session_git_state::cleanup_legacy(&cleanup_workspace, &cleanup_id)
    })
    .await??;
    Ok(store.inspection_load(session_id).await?.is_none() && workspace.is_dir())
}

/// Capture the launch baseline ([`capture_launch`]), publish it in place of
/// `expected` (nothing, or this launch's own pending marker; the first
/// publication wins) and pin the winner's objects. A capture that fails
/// after a pending marker was published replaces the marker with the error,
/// so no reader waits for it.
async fn publish_start(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    workspace: PathBuf,
    session_id: String,
    launched: std::sync::Arc<Launch>,
    expected: Option<String>,
    abandon: Abandon,
) -> Result<()> {
    let id = session_id.clone();
    let capturing = abandon.clone();
    let published = async {
        let inspection = tokio::task::spawn_blocking(move || {
            capture_launch_until(&workspace, &id, &launched, capturing)
        })
        .await??;
        let value = serde_json::to_string(&inspection)?;
        let won = store.inspection_cas(&session_id, expected.as_deref(), &value).await?;
        // Without a marker another launcher may simply have published first;
        // this launch's own marker can only have been replaced by mistake.
        ensure!(
            won || expected.is_none(),
            "the session's pending Git baseline marker was replaced during its capture"
        );
        anyhow::Ok(())
    }
    .await;
    if let Err(error) = published {
        // Whatever failed after the marker was published, readers are told
        // instead of waiting on a marker whose owner is still alive. An
        // abandoned capture is recorded by whoever abandoned it
        // ([`PendingBaseline::finish_by`]), which knows after how long.
        if let Some(marker) = expected.as_deref().filter(|_| !is_abandoned(&error)) {
            if let Err(marking) = mark_baseline_failed(store, &session_id, marker, &error).await {
                tracing::warn!(
                    session_id,
                    "could not record that the session's Git baseline failed: {marking:#}"
                );
            }
        }
        return Err(error);
    }
    if let Some(mut winner) = load(store, &session_id).await? {
        let started = std::time::Instant::now();
        let repositories = winner.repositories.len();
        winner.abandon = abandon;
        tokio::task::spawn_blocking(move || winner.pin()).await??;
        // One private ref per repository: minutes on a workspace of hundreds.
        tracing::info!(
            session_id,
            repositories,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "pinned the session's Git baseline"
        );
    }
    Ok(())
}

/// Replace this launch's pending `marker` with the reason its baseline could
/// not be captured or published.
async fn mark_baseline_failed(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    session_id: &str,
    marker: &str,
    error: &anyhow::Error,
) -> Result<()> {
    let mut failed: Inspection = serde_json::from_str(marker)?;
    failed.pending_owner = None;
    failed.baseline_error = Some(format!("{error:#}"));
    store
        .inspection_cas(session_id, Some(marker), &serde_json::to_string(&failed)?)
        .await?;
    Ok(())
}

/// How long a launch waits for its Git baseline before it starts the agent
/// anyway: `AH_LAUNCH_BASELINE_WAIT_MS` when set, else
/// [`DEFAULT_LAUNCH_BASELINE_WAIT`] (`specs/CLI/session.md` § "Capture cost").
#[must_use]
pub fn launch_baseline_wait() -> std::time::Duration {
    duration_ms_from_env("AH_LAUNCH_BASELINE_WAIT_MS", DEFAULT_LAUNCH_BASELINE_WAIT)
}

/// The launch wait when `AH_LAUNCH_BASELINE_WAIT_MS` is not set. A workspace
/// of a few repositories is captured well within it; one of hundreds took up
/// to 26 minutes (#672) and is captured while the agent runs instead.
pub const DEFAULT_LAUNCH_BASELINE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A launch baseline the launcher stopped waiting for: the capture goes on in
/// the background. The session's end must [`finish`](Self::finish) it before
/// it captures the end, or the end finds no baseline to finalize.
pub struct PendingBaseline {
    task: tokio::task::JoinHandle<Result<()>>,
    /// Tells the capture to stop when the session's end gives up on it.
    abandon: Abandon,
    /// Where the pending `marker` was published, so an abandoned capture can
    /// be recorded as failed in its place.
    store: std::sync::Arc<dyn ah_local_db::session_git_state::Store>,
    session_id: String,
    marker: String,
}

impl std::fmt::Debug for PendingBaseline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingBaseline")
            .field("session_id", &self.session_id)
            .field("finished", &self.task.is_finished())
            .finish_non_exhaustive()
    }
}

impl PendingBaseline {
    /// [`Self::finish_by`] the end bound from now ([`EndDeadline::from_env`]).
    pub async fn finish(self) -> Result<()> {
        self.finish_by(EndDeadline::from_env()).await
    }

    /// Wait for the capture to be published (or to fail), until `end`
    /// (SESSEND-AREQ1). A capture that fails or dies, panics included, ends
    /// the wait at once with its failure. At the deadline the capture is told
    /// to stop and is waited for at most the deadline's grace; one that has
    /// not stopped by then is left to stop on its own, its publication
    /// cancelled. Either way the baseline is then recorded as failed, saying
    /// after how long it was abandoned, and this returns an [`Abandoned`]
    /// error. A capture that completes within the grace is kept.
    pub async fn finish_by(mut self, end: EndDeadline) -> Result<()> {
        let started = tokio::time::Instant::now();
        if let Ok(joined) = tokio::time::timeout_at(end.at, &mut self.task).await {
            return joined?;
        }
        self.abandon.set();
        tracing::warn!(
            bound_ms = end.bound().as_millis() as u64,
            grace_ms = end.grace().as_millis() as u64,
            "the session's end stopped waiting for its Git launch baseline; abandoning the capture"
        );
        match tokio::time::timeout(end.grace(), &mut self.task).await {
            // It finished as it was told to stop: the baseline is complete.
            Ok(Ok(Ok(()))) => return Ok(()),
            Ok(Ok(Err(error))) if !is_abandoned(&error) => return Err(error),
            Ok(Ok(Err(_)) | Err(_)) => {}
            Err(_) => {
                // The capture runs on the blocking pool, which an abort does
                // not reach: it stops at its next check, within one Git
                // command. Only its publication is cancelled here.
                self.task.abort();
                tracing::warn!(
                    grace_ms = end.grace().as_millis() as u64,
                    "the session's Git launch baseline did not stop within its grace; \
                     leaving it behind"
                );
            }
        }
        let error = anyhow::Error::from(Abandoned).context(format!(
            "the session's end abandoned its Git launch baseline after {} ms (end bound {} ms)",
            started.elapsed().as_millis(),
            end.bound().as_millis()
        ));
        // Replaces only this launch's own marker: a baseline published
        // meanwhile is kept. The capture no longer publishes (it stopped or
        // was cancelled), so nothing replaces this afterwards. A store that
        // does not answer within the grace leaves the marker, which reads as
        // interrupted once this process exits.
        match tokio::time::timeout(
            end.grace(),
            mark_baseline_failed(&*self.store, &self.session_id, &self.marker, &error),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(marking)) => tracing::warn!(
                session_id = %self.session_id,
                "could not record that the session's Git baseline was abandoned: {marking:#}"
            ),
            Err(_) => tracing::warn!(
                session_id = %self.session_id,
                "the session store did not record the abandoned Git baseline within the grace"
            ),
        }
        Err(error)
    }
}

/// [`record_start`] for a launcher about to start its agent: waits for the
/// baseline at most `wait`. A baseline captured within it returns `None`, as
/// `record_start` would. Otherwise the capture continues in the background,
/// every repository it finishes from now on is recorded as captured after
/// launch, and the returned [`PendingBaseline`] must be finished before the
/// session's end is recorded.
pub async fn record_start_for_launch<S>(
    store: S,
    workspace: &Path,
    session_id: &str,
    wait: std::time::Duration,
) -> Result<Option<PendingBaseline>>
where
    S: ah_local_db::session_git_state::Store + 'static,
{
    use tracing::Instrument as _;
    if !start_needed(&store, workspace, session_id).await? {
        return Ok(None);
    }
    // The pending marker goes first, so that from now on every process sees a
    // capture under way: the daemon does not start a second one, inspection
    // answers that the changes are still being captured, and an end recorded
    // elsewhere says why it cannot be.
    let marker = serde_json::to_string(&Inspection {
        workspace: dunce::canonicalize(workspace)?,
        repositories: Vec::new(),
        session_id: session_id.to_owned(),
        finalized: false,
        retained: false,
        started_at: ah_badge_attribution::unix_now(),
        pending_owner: Some(std::process::id()),
        baseline_error: None,
        abandon: Abandon::default(),
    })?;
    if !store.inspection_cas(session_id, None, &marker).await? {
        return Ok(None); // Another process records this session's baseline.
    }
    let store: std::sync::Arc<dyn ah_local_db::session_git_state::Store> =
        std::sync::Arc::new(store);
    let launched = std::sync::Arc::new(Launch::default());
    let abandon = Abandon::default();
    let mut task = tokio::spawn(
        {
            let launched = launched.clone();
            let workspace = workspace.to_path_buf();
            let session_id = session_id.to_owned();
            let abandon = abandon.clone();
            let store = store.clone();
            let marker = marker.clone();
            async move {
                publish_start(
                    &*store,
                    workspace,
                    session_id,
                    launched,
                    Some(marker),
                    abandon,
                )
                .await
            }
        }
        .in_current_span(),
    );
    match tokio::time::timeout(wait, &mut task).await {
        Ok(joined) => joined?.map(|()| None),
        Err(_) => {
            // Set before the agent can start, so a repository finished after
            // this point is never taken for one captured before the agent ran.
            launched.start();
            tracing::info!(
                session_id,
                wait_ms = wait.as_millis() as u64,
                "the agent starts while the session's Git baseline is still being captured or \
                 pinned; repositories captured from now on are recorded as captured after launch"
            );
            Ok(Some(PendingBaseline {
                task,
                abandon,
                store,
                session_id: session_id.to_owned(),
                marker,
            }))
        }
    }
}

/// First finalized publication wins, including explicit capture failures.
///
/// Returns the session's badge attribution events
/// ([`Inspection::badge_attribution`]) when this call is the one that
/// finalized the inspection, and none otherwise — so a session's commits are
/// attributed once however many times its end is recorded. The caller records
/// them with the session (its `events.ahr` and durable event log).
pub async fn record_end(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    workspace: &Path,
    session_id: &str,
) -> Result<Vec<ah_rest_api_contract::SessionEvent>> {
    Ok(
        record_end_by(store, workspace, session_id, EndDeadline::from_env())
            .await?
            .events,
    )
}

/// What [`record_end_by`] recorded.
#[derive(Debug, Default)]
pub struct RecordedEnd {
    /// The session's badge attribution events ([`record_end`]).
    pub events: Vec<ah_rest_api_contract::SessionEvent>,
    /// Repositories whose end was not captured because the end bound ran out
    /// (SESSEND-AREQ1); they carry an [`Abandoned`] capture error.
    pub abandoned: usize,
    /// The first few of those repositories, by path in the workspace.
    pub abandoned_paths: Vec<PathBuf>,
    /// Whether badge attribution was abandoned at the end bound. The end is
    /// recorded either way; `events` then holds none.
    pub attribution_abandoned: bool,
}

/// [`record_end`], bounded by `end` (SESSEND-AREQ1): capture, pinning and
/// attribution stop at the deadline, recording what was captured by then,
/// and the whole call returns within the deadline's grace after it. When
/// capture and pinning ran out even of that, it fails with [`Abandoned`].
/// Attribution that runs out does not: the end is recorded, without the
/// session's attribution ([`RecordedEnd::attribution_abandoned`]).
pub async fn record_end_by(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    workspace: &Path,
    session_id: &str,
    end: EndDeadline,
) -> Result<RecordedEnd> {
    let abandon = end.abandon();
    let (winner, abandoned, abandoned_paths) = within_end(end, &abandon, session_id, async {
        finalize_end(store, workspace, session_id, &abandon).await
    })
    .await?;
    let mut recorded = RecordedEnd {
        events: Vec::new(),
        abandoned,
        abandoned_paths,
        attribution_abandoned: false,
    };
    let Some(winner) = winner else {
        return Ok(recorded);
    };
    let attribution = tokio::task::spawn_blocking(move || winner.badge_attribution());
    match tokio::time::timeout_at(end.at + end.grace(), attribution).await {
        Ok(events) => recorded.events = events?,
        Err(_) => {
            // The blocking attribution stops at its next repository.
            abandon.set();
            tracing::warn!(
                session_id,
                bound_ms = end.bound().as_millis() as u64,
                "stopped attributing the session's commits at the session's end bound; its Git \
                 end is recorded"
            );
            recorded.attribution_abandoned = true;
        }
    }
    Ok(recorded)
}

/// Run `recording`, a session's end Git finalization whose blocking work
/// stops at `abandon`, for at most `end`'s deadline plus its grace
/// (SESSEND-AREQ1). When that runs out, `abandon` is set and an [`Abandoned`]
/// error is returned: the blocking work stops at its next check, and nothing
/// waits for it any longer.
async fn within_end<T>(
    end: EndDeadline,
    abandon: &Abandon,
    session_id: &str,
    recording: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    match tokio::time::timeout_at(end.at + end.grace(), recording).await {
        Ok(recorded) => recorded,
        Err(_) => {
            abandon.set();
            tracing::warn!(
                session_id,
                bound_ms = end.bound().as_millis() as u64,
                "stopped waiting to record the session's Git end at the session's end bound"
            );
            Err(anyhow::Error::from(Abandoned).context(format!(
                "the session's Git end was not recorded within the end bound ({} ms)",
                end.bound().as_millis()
            )))
        }
    }
}

/// Record the session's end ([`record_end`]'s capture and publication) and
/// return the finalized inspection when this call is the one that finalized
/// it, `None` otherwise; the published end is pinned either way. Also returns
/// how many repositories' ends were abandoned at `abandon`.
async fn finalize_end(
    store: &(impl ah_local_db::session_git_state::Store + ?Sized),
    workspace: &Path,
    session_id: &str,
    abandon: &Abandon,
) -> Result<(Option<Inspection>, usize, Vec<PathBuf>)> {
    let cleanup_workspace = workspace.to_path_buf();
    let cleanup_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || {
        ah_local_db::session_git_state::cleanup_legacy(&cleanup_workspace, &cleanup_id)
    })
    .await??;

    let Some(expected) = store.inspection_load(session_id).await? else {
        return Ok((None, 0, Vec::new()));
    };
    let mut inspection: Inspection = serde_json::from_str(&expected)?;
    if inspection.finalized {
        return Ok((None, 0, Vec::new()));
    }
    inspection.abandon = abandon.clone();
    match inspection.status() {
        BaselineStatus::Ready => {}
        BaselineStatus::Capturing => anyhow::bail!(
            "the session's Git launch baseline is still being captured by process {}; \
             its end is not recorded",
            inspection.pending_owner.unwrap_or_default()
        ),
        BaselineStatus::Interrupted(reason) => {
            anyhow::bail!("the session has no complete Git launch baseline: {reason}")
        }
    }
    let workspace = workspace.to_path_buf();
    tracing::info!(
        session_id,
        repositories = inspection.repositories.len(),
        "capturing the session's final Git state"
    );
    let started = std::time::Instant::now();
    let inspection = tokio::task::spawn_blocking(move || -> Result<Inspection> {
        ensure!(
            inspection.workspace == dunce::canonicalize(&workspace)?,
            "inspection workspace changed"
        );
        inspection.refresh()?;
        inspection.finalized = true;
        Ok(inspection)
    })
    .await??;
    let mut abandoned_paths = inspection.abandoned_paths();
    let abandoned = abandoned_paths.len();
    abandoned_paths.truncate(ABANDONED_NAMED);
    let captured = inspection.repositories.iter().filter(|r| r.end.is_some()).count();
    if abandoned > 0 && captured == 0 {
        // Nothing to record: leave the end unfinalized, so a later end (the
        // daemon's) can still capture all of it.
        tracing::warn!(
            session_id,
            abandoned,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "the session's end bound ran out before any repository's final Git state was \
             captured; its end is not recorded"
        );
        return Ok((None, abandoned, abandoned_paths));
    }
    if abandoned > 0 {
        tracing::warn!(
            session_id,
            abandoned,
            first_abandoned = %abandoned_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            repositories = inspection.repositories.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "the session's end bound ran out: recorded the final Git state of the repositories \
             captured by then and marked the rest abandoned"
        );
    }
    tracing::info!(
        session_id,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "captured the session's final Git state"
    );
    let won = store
        .inspection_cas(
            session_id,
            Some(&expected),
            &serde_json::to_string(&inspection)?,
        )
        .await?;
    let Some(mut winner) = load(store, session_id).await? else {
        return Ok((None, abandoned, abandoned_paths));
    };
    // Pinning and attribution run past the capture's deadline, within the
    // grace: a finalized end whose objects are not pinned could lose them.
    winner.abandon = abandon.without_deadline();
    let winner = tokio::task::spawn_blocking(move || -> Result<Option<Inspection>> {
        winner.pin()?;
        Ok((won && winner.finalized).then_some(winner))
    })
    .await??;
    Ok((winner, abandoned, abandoned_paths))
}

/// How many of the repositories whose end was abandoned [`RecordedEnd`]
/// names; the log and the operator message say how many there were in all.
const ABANDONED_NAMED: usize = 5;

/// The session owner's requests that no session has seen merged yet, as
/// merge candidates for the finalizing session's checkout
/// (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git"): the
/// requests the owner's sessions opened, each with its latest head and
/// latest recorded base branch, folded from their stored request events as
/// the ledger folds them ([`ah_analytics::open_pull_requests`];
/// the store reads those events alone,
/// [`crate::models::SessionStore::badge_owner_request_events`]). Best
/// effort: a store that cannot read them yields none, and the session's
/// finalization goes on.
async fn open_badge_requests<S>(
    store: &S,
    session_id: &str,
) -> Vec<ah_badge_attribution::MergeCandidate>
where
    S: crate::models::SessionStore + ?Sized,
{
    let sessions = match store.badge_owner_request_events(session_id).await {
        Ok(sessions) => sessions,
        Err(error) => {
            tracing::warn!(
                session_id,
                "could not read the session owner's open requests: {error:#}"
            );
            return Vec::new();
        }
    };
    open_requests_of(&sessions)
        .into_iter()
        .map(|(candidate, _)| candidate)
        .collect()
}

/// The open requests of a badge owner, folded from the stored request
/// events of their sessions (`sessions`, by session id) as the ledger folds
/// them ([`ah_analytics::open_pull_requests`]), as merge candidates, each
/// with the time a session first opened it (Unix seconds). The one fold
/// both detectors use (`specs/Public-Telemetry-Badges.md` §1 item 5): the
/// finalization check ([`open_badge_requests`]) and the periodic detector
/// (`crate::badge_periodic_merge`). A request of an unknown forge is
/// dropped.
pub(crate) fn open_requests_of(
    sessions: &[(String, Vec<ah_rest_api_contract::SessionEvent>)],
) -> Vec<(ah_badge_attribution::MergeCandidate, u64)> {
    open_requests_with_sessions_of(sessions)
        .into_iter()
        .map(|(candidate, opened_at, _)| (candidate, opened_at))
        .collect()
}

/// [`open_requests_of`], each request also with **its own sessions**: the
/// ids of the given sessions whose events opened or updated it or named its
/// base branch. The periodic detector delivers a request's observation only
/// to the servers that hold one of them (`specs/Public-Telemetry-Badges.md`
/// §2 item 2, "Session-less merge observations", D6).
pub(crate) fn open_requests_with_sessions_of(
    sessions: &[(String, Vec<ah_rest_api_contract::SessionEvent>)],
) -> Vec<(
    ah_badge_attribution::MergeCandidate,
    u64,
    std::collections::BTreeSet<String>,
)> {
    use ah_domain_types::telemetry_badge::BadgePullRequestAction;
    let observations: Vec<ah_analytics::BadgeObservations> = sessions
        .iter()
        .map(|(id, events)| ah_analytics::ledger_observations(id, events))
        .collect();
    let mut owners: std::collections::BTreeMap<
        (String, String, u64),
        std::collections::BTreeSet<String>,
    > = std::collections::BTreeMap::new();
    for ((session_id, _), session) in sessions.iter().zip(&observations) {
        let requests = session
            .pull_requests
            .iter()
            .filter(|request| {
                matches!(
                    request.action,
                    BadgePullRequestAction::Opened | BadgePullRequestAction::Updated
                )
            })
            .map(|request| {
                (
                    request.repo_fingerprint.clone(),
                    request.forge_kind.clone(),
                    request.pr_number,
                )
            });
        let bases = session.pull_request_bases.iter().map(|base| {
            (
                base.repo_fingerprint.clone(),
                base.forge_kind.clone(),
                base.pr_number,
            )
        });
        for key in requests.chain(bases) {
            owners.entry(key).or_default().insert(session_id.clone());
        }
    }
    ah_analytics::open_pull_requests(&observations)
        .into_iter()
        .filter_map(|request| {
            let own = owners
                .get(&(
                    request.repo_fingerprint.clone(),
                    request.forge_kind.clone(),
                    request.pr_number,
                ))
                .cloned()
                .unwrap_or_default();
            Some((
                ah_badge_attribution::MergeCandidate {
                    forge_kind: ah_rest_api_contract::BadgeForgeKind::parse(&request.forge_kind)?,
                    repo_fingerprint: request.repo_fingerprint,
                    number: request.pr_number,
                    head_sha: request.head_sha,
                    base_branch: request.base_branch,
                },
                request.opened_at,
                own,
            ))
        })
        .collect()
}

/// [`record_end`], and for the call that finalized the inspection also the
/// merges of the session owner's open requests that its checkout shows
/// ([`Inspection::badge_merge_observations`]), after the attribution events.
async fn record_end_with_merges<S>(
    store: &S,
    workspace: &Path,
    session_id: &str,
) -> Result<Vec<ah_rest_api_contract::SessionEvent>>
where
    S: ah_local_db::session_git_state::Store + crate::models::SessionStore + ?Sized,
{
    // The daemon's end is not on any process's exit path and nothing waits
    // for it at a terminal: it captures the whole end, however long that
    // takes (the end bound, SESSEND-AREQ1, is the launching process's).
    let (Some(winner), _, _) =
        finalize_end(store, workspace, session_id, &Abandon::default()).await?
    else {
        return Ok(Vec::new());
    };
    let candidates = open_badge_requests(store, session_id).await;
    Ok(tokio::task::spawn_blocking(move || {
        let mut events = winner.badge_attribution();
        events.extend(winner.badge_merge_observations(&candidates));
        events
    })
    .await?)
}

/// Record `session`'s Git inspection: its baseline while it runs, its end
/// once terminal. The end's badge attribution events are added to the
/// session through `store`, like every other session event, so they reach
/// its `events.ahr`, its durable event log and its live subscribers.
pub(crate) async fn record_session<S>(store: &S, session: &ah_rest_api_contract::Session)
where
    S: ah_local_db::session_git_state::Store + crate::models::SessionStore + ?Sized,
{
    // A workspace on another host, or inside a VM or container, is not on
    // this machine's filesystem.
    if session.workspace.host.is_some()
        || matches!(
            session.workspace.snapshot_provider.as_str(),
            "vm" | "remote-vm" | "devcontainer" | "remote-devcontainer"
        )
    {
        return;
    }
    let workspace = Path::new(&session.workspace.mount_path);
    if !workspace.is_absolute() {
        return;
    }
    // The session's end nudges the repository state fetcher for its
    // repositories' remotes, so the model catches the push the session just
    // made (`specs/Repository-State-Fetcher.md` § "Nudges"). Coalesced by
    // the fetcher, so a repeated terminal write costs nothing.
    if session.status.is_terminal() {
        if let Some(nudge) = store.repository_nudge() {
            let org_id = session.org_id.as_deref().unwrap_or(ah_local_db::DEFAULT_TENANT_ID);
            nudge.session_ended(org_id, workspace);
        }
    }
    if session.base_snapshot.is_some() {
        return;
    }
    let result = if session.status.is_terminal() {
        match record_end_with_merges(store, workspace, &session.id).await {
            Ok(events) => {
                for event in events {
                    if let Err(error) = store.add_session_event(&session.id, event).await {
                        tracing::warn!(session_id = %session.id, "could not record a badge attribution event: {error:#}");
                    }
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    } else {
        record_start(store, workspace, &session.id).await
    };
    if let Err(error) = result {
        tracing::warn!(session_id = %session.id, "could not capture session Git inspection: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    // Real Git and filesystem boundaries; no agent or Git adapter is mocked.
    use super::*;
    use ah_local_db::session_git_state::Store;
    use ah_process_output::ReliableOutput;
    use std::io::Write;

    /// The session's Git commands inherit none of the server's secrets, and
    /// keep what Git needs from the server's environment.
    #[test]
    fn a_session_git_command_inherits_no_server_secret() {
        let git = command(Path::new("."));
        assert!(
            ah_core::server_secrets::command_is_scrubbed(&git),
            "a session Git command inherits the server's secrets"
        );
        for kept in ["HOME", "PATH", "SSH_AUTH_SOCK", "LANG"] {
            assert!(
                !git.get_envs().any(|(name, value)| name == kept && value.is_none()),
                "{kept} is removed from Git's environment"
            );
        }
    }

    /// What a real Git child of this process sees: an alias that runs `env`
    /// prints the environment Git was started with.
    #[test]
    #[serial_test::serial(env)]
    fn a_real_session_git_child_holds_no_server_secret() {
        let repo = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(repo.path())
            .reliable_output()
            .unwrap();
        assert!(init.status.success());
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
            std::env::set_var("AH_SHIELD_SECRET", "planted-shield");
            std::env::set_var("AH_SESSION_ID", "kept-session");
        }
        let output = command(repo.path())
            .args(["-c", "alias.environment=!env", "environment"])
            .reliable_output()
            .unwrap();
        unsafe {
            std::env::remove_var("AH_VAULT_PASSPHRASE");
            std::env::remove_var("AH_SHIELD_SECRET");
            std::env::remove_var("AH_SESSION_ID");
        }
        let seen = String::from_utf8_lossy(&output.stdout);
        assert!(
            seen.contains("AH_SESSION_ID=kept-session"),
            "vacuity: {seen}"
        );
        assert!(!seen.contains("planted"), "{seen}");
    }

    struct Fixture {
        directory: tempfile::TempDir,
        session: String,
        log: PathBuf,
        store: ah_local_db::SessionStore,
        db: ah_local_db::Database,
        host: tempfile::TempDir,
    }

    impl Fixture {
        async fn new() -> Self {
            let host = tempfile::tempdir().unwrap();
            let db = ah_local_db::Database::open_sqlite_path(
                &host.path().join("host.sqlite"),
                &Default::default(),
            )
            .await
            .unwrap();
            let tenant = ah_local_db::TenantContext::default();
            let session = uuid::Uuid::new_v4().to_string();
            ah_local_db::models::test_insert_minimal_session_row(
                db.pool(),
                &session,
                tenant.org_id().as_str(),
            )
            .await
            .unwrap();
            Self {
                store: ah_local_db::SessionStore::new(db.pool(), &tenant),
                db,
                host,
                directory: tempfile::tempdir().unwrap(),
                session,
                log: tempfile::NamedTempFile::new().unwrap().keep().unwrap().1,
            }
        }
        fn repo(&self, name: &str) -> PathBuf {
            let path = self.directory.path().join(name);
            fs::create_dir_all(&path).unwrap();
            let initialized = command(&path)
                .env_remove("GIT_WORK_TREE")
                .args(["init", "-q"])
                .reliable_output()
                .unwrap();
            fs::write(&self.log, format!("git init: {initialized:?}\n")).unwrap();
            assert!(initialized.status.success(), "{}", self.log.display());
            git(&path, &["config", "user.email", "test@example.org"]).unwrap();
            git(&path, &["config", "user.name", "Test"]).unwrap();
            fs::write(path.join("file"), "baseline\n").unwrap();
            git(&path, &["add", "."]).unwrap();
            git(&path, &["commit", "-qm", "baseline"]).unwrap();
            path
        }
        async fn start(&self) {
            record_start(&self.store, self.directory.path(), &self.session).await.unwrap();
        }
        async fn diff(&self, terminal: bool) -> Diff {
            let inspection = load(&self.store, &self.session).await.unwrap().unwrap();
            let diff = inspection.diff(self.directory.path(), terminal).unwrap();
            fs::write(&self.log, &diff.diff).unwrap();
            diff
        }
        async fn finish(&self) {
            record_end(&self.store, self.directory.path(), &self.session).await.unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = fs::metadata(&self.log).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.log.display()
                );
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_host_stat_cache_detects_restored_mtime() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        let file = repo.join("file");
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        capture_start(f.directory.path(), &f.session).unwrap();
        capture_start(f.directory.path(), &f.session).unwrap();
        #[cfg(unix)]
        assert_eq!(
            HASHED_FILES.with(std::cell::Cell::get),
            0,
            "unchanged files lost the host stat cache"
        );
        fs::write(&file, "modified\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(HASHED_FILES.with(std::cell::Cell::get), 1);
        assert_eq!(
            text(
                &repo,
                &["show", &format!("{}:file", saved.repositories[0].start)]
            )
            .unwrap(),
            "modified\n"
        );
    }

    /// Commit `count` files, then wait until host fingerprints accept them
    /// (a file whose ctime is within the last second is always re-read).
    async fn committed_files(repo: &Path, count: usize) {
        for index in 0..count {
            fs::write(
                repo.join(format!("tracked-{index}")),
                format!("tracked {index}\n"),
            )
            .unwrap();
        }
        git(repo, &["add", "--", "tracked-*"]).unwrap();
        git(repo, &["commit", "-qm", "tracked"]).unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }

    /// A new `ah` process starts with an empty host stat cache.
    fn new_process() {
        cache_lock(stat_caches()).unwrap().clear();
    }

    fn hashed_files() -> usize {
        HASHED_FILES.with(std::cell::Cell::get)
    }

    /// Issue 2026-11-04 (an in-place launch's Git baseline re-hashes every
    /// file): in a new process the launch capture must cost what `git status`
    /// costs plus hashing the files that differ from the index, not a read of
    /// every file. Index flags still cannot hide a change, the user's index is
    /// left alone, and the launch says that it is capturing.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[tracing_test::traced_test]
    async fn session_git_launch_hashes_only_files_that_differ_from_the_index() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        committed_files(&repo, 200).await;
        fs::write(repo.join("tracked-1"), "hidden by assume-unchanged\n").unwrap();
        git(&repo, &["update-index", "--assume-unchanged", "tracked-1"]).unwrap();
        fs::write(repo.join("tracked-2"), "hidden by skip-worktree\n").unwrap();
        git(&repo, &["update-index", "--skip-worktree", "tracked-2"]).unwrap();
        fs::remove_file(repo.join("tracked-3")).unwrap();
        fs::write(repo.join("untracked"), "new\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        new_process();
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(
            hashed_files(),
            3,
            "the launch must hash only the two edits and the new file, not every file"
        );
        let start = &saved.repositories[0].start;
        for (path, content) in [
            ("tracked-1", "hidden by assume-unchanged\n"),
            ("tracked-2", "hidden by skip-worktree\n"),
            ("untracked", "new\n"),
            ("tracked-0", "tracked 0\n"),
            ("file", "baseline\n"),
        ] {
            assert_eq!(
                text(&repo, &["show", &format!("{start}:{path}")]).unwrap(),
                content,
                "{path}"
            );
        }
        assert!(git(&repo, &["show", &format!("{start}:tracked-3")]).is_err());
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        assert!(logs_contain("capturing the session's Git baseline"));
        assert!(logs_contain("captured the session's Git baseline"));
    }

    /// The launch progress comes from a reporter thread, so it keeps coming
    /// while a single large repository is still being hashed rather than only
    /// between repositories.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[tracing_test::traced_test]
    async fn session_git_launch_reports_progress_while_a_repository_is_captured() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        committed_files(&repo, 50).await;
        new_process();
        let inspection = Inspection {
            workspace: dunce::canonicalize(f.directory.path()).unwrap(),
            repositories: vec![Repository {
                path: PathBuf::from("repo"),
                head: None,
                start: String::new(),
                end: None,
                capture_error: None,
                stat: None,
                end_head: None,
                start_tips: Vec::new(),
                at_launch: true,
                after_launch: false,
            }],
            session_id: f.session.clone(),
            finalized: false,
            retained: false,
            started_at: 0,
            pending_owner: None,
            baseline_error: None,
            abandon: Abandon::default(),
        };
        // Hold the capture open until the reporter has spoken: on a loaded host
        // the reporter thread can first run after a short capture has ended, so
        // no interval, however small, makes a free-running capture long enough.
        // The deadline only turns a silent reporter into a failure, not a hang.
        fn wait_for_a_report(_: &Path) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while BASELINE_REPORTS.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the reporter stayed silent during the capture"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        INDEX_LISTED.with(|hook| hook.set(Some(wait_for_a_report)));
        let saved = capture_baseline(
            inspection,
            std::time::Duration::from_millis(1),
            &Launch::default(),
        )
        .unwrap();
        INDEX_LISTED.with(|hook| hook.set(None));
        assert_eq!(saved.repositories.len(), 1);
        assert!(logs_contain("still capturing the session's Git baseline"));
        assert!(logs_contain("captured=0 repositories=1"));
    }

    /// The end capture runs in another process than the launch and must not
    /// trust the agent-writable index; the fingerprints recorded with the
    /// launch baseline let it re-read only what changed since the launch.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_end_capture_rereads_only_files_changed_since_launch() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        for index in 0..20 {
            fs::write(repo.join(format!("untracked-{index}")), "untracked\n").unwrap();
        }
        committed_files(&repo, 200).await;
        new_process();
        f.start().await;
        fs::write(repo.join("tracked-7"), "agent change\n").unwrap();
        git(&repo, &["add", "tracked-7"]).unwrap();
        new_process();
        let mut inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        inspection.refresh().unwrap();
        assert_eq!(
            hashed_files(),
            1,
            "the end capture must re-read only the file the agent changed"
        );
        let end = inspection.repositories[0].end.clone().unwrap();
        for (path, content) in [
            ("tracked-7", "agent change\n"),
            ("tracked-8", "tracked 8\n"),
            ("untracked-0", "untracked\n"),
        ] {
            assert_eq!(
                text(&repo, &["show", &format!("{end}:{path}")]).unwrap(),
                content,
                "{path}"
            );
        }
    }

    /// The fingerprint blob lives in the agent-writable object database. An
    /// agent that rewrites it to vouch for its own edit must not hide that
    /// edit: the blob is verified against the host-stored id before use.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_forged_launch_fingerprints_cannot_hide_a_change() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        f.start().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        let stat = saved.repositories[0].stat.clone().expect("launch fingerprints recorded");
        let file = repo.join("file");
        fs::write(&file, "agent change\n").unwrap();
        // Let the edit age until a host fingerprint of it is accepted.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let mut forged: Fingerprints =
            serde_json::from_slice(&git(&repo, &["cat-file", "blob", &stat]).unwrap()).unwrap();
        forged.get_mut("file").unwrap().fingerprint = fingerprint(
            &fs::symlink_metadata(&file).unwrap(),
            false,
            Some(&"100644"),
            true,
        )
        .unwrap();
        let forged = serde_json::to_vec(&forged).unwrap();
        let forged_path = repo.join(".git/forged");
        fs::write(&forged_path, &forged).unwrap();
        let forged_oid = text(
            &repo,
            &[
                "hash-object",
                "-w",
                "--no-filters",
                forged_path.to_str().unwrap(),
            ],
        )
        .unwrap();
        let loose = |oid: &str| repo.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        fs::set_permissions(loose(&stat), fs::Permissions::from_mode(0o644)).unwrap();
        fs::copy(loose(forged_oid.trim()), loose(&stat)).unwrap();
        assert_eq!(
            git(&repo, &["cat-file", "blob", &stat]).unwrap(),
            forged,
            "Git serves the forged fingerprints under the recorded id"
        );
        new_process();
        f.finish().await;
        assert!(f.diff(true).await.diff.contains("+agent change"));
    }

    /// The index records a file's blob after Git's checkin conversion, but
    /// capture records the unconverted bytes. A launch must not take an
    /// index blob that differs from the file's bytes.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_records_unconverted_bytes_of_converted_files() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        fs::write(repo.join(".gitattributes"), "* text=auto\n").unwrap();
        fs::write(repo.join("crlf"), "one\r\ntwo\r\n").unwrap();
        fs::write(repo.join("lf"), "one\ntwo\n").unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-qm", "converted"]).unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        new_process();
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(
            hashed_files(),
            1,
            "only the file whose index blob is not its bytes is hashed"
        );
        let start = &saved.repositories[0].start;
        for path in ["crlf", "lf"] {
            assert_eq!(
                text(&repo, &["rev-parse", &format!("{start}:{path}")]).unwrap(),
                text(&repo, &["hash-object", "--no-filters", path]).unwrap(),
                "{path}"
            );
        }
    }

    /// Age a file so that it, or an index stamp compared with it, is
    /// deterministically older or newer than the rest of a test's repository.
    #[cfg(unix)]
    fn set_mtime(path: &Path, time: std::time::SystemTime) {
        fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    #[cfg(unix)]
    fn years_after_epoch(years: u64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(years * 365 * 24 * 3600)
    }

    /// A repository whose `old` file predates its index and whose `file` was
    /// modified after the index's recorded write time, so `file` is racy.
    #[cfg(unix)]
    async fn racy_repository(f: &Fixture) -> PathBuf {
        let repo = f.repo("repo");
        fs::write(repo.join("old"), "old\n").unwrap();
        git(&repo, &["add", "old"]).unwrap();
        git(&repo, &["commit", "-qm", "old"]).unwrap();
        set_mtime(&repo.join("old"), years_after_epoch(30));
        git(&repo, &["update-index", "--refresh"]).unwrap();
        // Setting the mtime changed the ctime, and a fingerprint refuses a
        // file whose ctime is this recent.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        repo
    }

    /// Git's racy-clean rule (https://git-scm.com/docs/racy-git): an entry
    /// whose file is not older than the index may have changed unseen, so the
    /// launch re-reads it even though its stat data matches.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_rereads_files_not_older_than_the_index() {
        let f = Fixture::new().await;
        let repo = racy_repository(&f).await;
        set_mtime(&repo.join(".git/index"), years_after_epoch(35));
        new_process();
        capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(hashed_files(), 1, "only the racy file is re-read");
    }

    /// A split index is judged by its main file alone. A shared part left
    /// behind by an older generation must not make every newer file look
    /// racy, and a racy entry must still be re-read.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_judges_a_split_index_by_its_main_file() {
        let f = Fixture::new().await;
        let repo = racy_repository(&f).await;
        git(&repo, &["update-index", "--split-index"]).unwrap();
        let stale = repo.join(format!(".git/sharedindex.{}", "0".repeat(40)));
        fs::write(&stale, "older generation").unwrap();
        set_mtime(&stale, years_after_epoch(35));
        new_process();
        capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(
            hashed_files(),
            0,
            "an old shared index must not cost a re-read"
        );
        set_mtime(&repo.join(".git/index"), years_after_epoch(35));
        new_process();
        capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(hashed_files(), 1, "only the racy file is re-read");
    }

    /// A concurrent `git status` may rewrite the index after the listing was
    /// read. The new write time says nothing about the listed entries, so the
    /// racy check must use the time stamped before the listing.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_stamps_the_index_before_listing_it() {
        let f = Fixture::new().await;
        let repo = racy_repository(&f).await;
        set_mtime(&repo.join(".git/index"), years_after_epoch(35));
        fn concurrent_rewrite(index: &Path) {
            set_mtime(
                index,
                std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
            );
        }
        INDEX_LISTED.with(|hook| hook.set(Some(concurrent_rewrite)));
        new_process();
        capture_start(f.directory.path(), &f.session).unwrap();
        INDEX_LISTED.with(|hook| hook.set(None));
        assert_eq!(
            hashed_files(),
            1,
            "a rewrite after the listing must not vouch for it"
        );
    }

    /// Entries that carry no usable blob for a regular file's bytes: an
    /// unmerged path, an intent-to-add path, a symlink and a gitlink. Each
    /// must be recorded from the working tree (or skipped, for the gitlink's
    /// directory) and must not disturb reuse of the entries after it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_handles_entries_without_a_reusable_blob() {
        use std::io::Write as _;
        use std::process::Stdio;
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        let head = text(&repo, &["rev-parse", "HEAD"]).unwrap();
        let head = head.trim();
        let blob = text(&repo, &["rev-parse", "HEAD:file"]).unwrap();
        let blob = blob.trim();
        std::os::unix::fs::symlink("file", repo.join("link")).unwrap();
        fs::write(repo.join("zz-reused"), "reused\n").unwrap();
        git(&repo, &["add", "link", "zz-reused"]).unwrap();
        git(&repo, &["commit", "-qm", "link"]).unwrap();
        fs::write(repo.join("intent"), "intended\n").unwrap();
        git(&repo, &["add", "--intent-to-add", "intent"]).unwrap();
        fs::write(repo.join("conflicted"), "<<<<<<< ours\n").unwrap();
        fs::create_dir(repo.join("submodule")).unwrap();
        let mut update = command(&repo)
            .current_dir(&repo)
            .args(["update-index", "--index-info"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        write!(
            update.stdin.as_mut().unwrap(),
            "100644 {blob} 1\tconflicted\n100644 {blob} 2\tconflicted\n100644 {blob} 3\tconflicted\n160000 {head} 0\tsubmodule\n"
        )
        .unwrap();
        assert!(update.wait().unwrap().success());
        set_mtime(&repo.join("file"), years_after_epoch(30));
        set_mtime(&repo.join("zz-reused"), years_after_epoch(30));
        git(&repo, &["update-index", "--refresh"]).ok();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        // The index was just written, so only entries older than it can be
        // reused; `file` and `zz-reused` are, and the rest have no usable blob.
        new_process();
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(hashed_files(), 3, "the link, the intent and the conflict");
        let start = &saved.repositories[0].start;
        for (path, content) in [
            ("intent", "intended\n"),
            ("conflicted", "<<<<<<< ours\n"),
            ("file", "baseline\n"),
            ("zz-reused", "reused\n"),
        ] {
            assert_eq!(
                text(&repo, &["show", &format!("{start}:{path}")]).unwrap(),
                content,
                "{path}"
            );
        }
        assert!(
            text(&repo, &["ls-tree", start, "link"]).unwrap().starts_with("120000 "),
            "a symlink stays a symlink"
        );
    }

    /// An entry's blob can be absent from this repository (a partial clone, a
    /// pruned object) while its stat data still matches. The launch must read
    /// the file instead: recording an object that does not exist would fail the
    /// tree and lose this repository's baseline.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_hashes_a_file_whose_index_blob_is_missing() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        fs::write(repo.join("absent"), "absent\n").unwrap();
        git(&repo, &["add", "absent"]).unwrap();
        git(&repo, &["commit", "-qm", "absent"]).unwrap();
        let blob = text(&repo, &["rev-parse", "HEAD:absent"]).unwrap();
        let blob = blob.trim();
        fs::remove_file(repo.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        new_process();
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(hashed_files(), 1, "only the file without its blob is read");
        assert_eq!(saved.repositories.len(), 1, "the baseline survives");
        assert_eq!(
            text(
                &repo,
                &["show", &format!("{}:absent", saved.repositories[0].start)]
            )
            .unwrap(),
            "absent\n"
        );
    }

    /// A checkout with no index file has nothing to reuse: every tracked file
    /// is read from the working tree, and no index is created for it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_without_an_index_hashes_the_tracked_files() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        committed_files(&repo, 5).await;
        fs::write(repo.join("tracked-1"), "edited\n").unwrap();
        fs::remove_file(repo.join(".git/index")).unwrap();
        new_process();
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(hashed_files(), 6, "five tracked files and the original");
        assert_eq!(
            text(
                &repo,
                &[
                    "show",
                    &format!("{}:tracked-1", saved.repositories[0].start)
                ]
            )
            .unwrap(),
            "edited\n"
        );
        assert!(!repo.join(".git/index").exists());
    }

    /// A workspace of many repositories, each with `files` untracked files:
    /// files without an index entry, which the baseline reads and hashes.
    fn many_repositories(f: &Fixture, repositories: usize, files: usize) {
        for index in 0..repositories {
            let repo = f.repo(&format!("repo-{index:02}"));
            for file in 0..files {
                fs::write(
                    repo.join(format!("untracked-{file}")),
                    format!("{index}-{file}\n"),
                )
                .unwrap();
            }
        }
    }

    fn launch_store(f: &Fixture) -> ah_local_db::SessionStore {
        ah_local_db::SessionStore::new(f.db.pool(), &ah_local_db::TenantContext::default())
    }

    /// #672: a launch waits for its Git baseline at most the launch wait. A
    /// workspace whose capture takes longer (here 24 repositories of 1,500
    /// untracked files, which no host captures within 50 ms) returns with the
    /// capture still running. The capture then publishes every repository,
    /// marked as captured after launch, and the session's end is recorded
    /// against it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn session_git_launch_waits_for_its_baseline_at_most_the_launch_wait() {
        let f = Fixture::new().await;
        const REPOSITORIES: usize = 24;
        many_repositories(&f, REPOSITORIES, 1500);
        let wait = std::time::Duration::from_millis(50);
        let started = std::time::Instant::now();
        let pending =
            record_start_for_launch(launch_store(&f), f.directory.path(), &f.session, wait)
                .await
                .unwrap()
                .unwrap_or_else(|| {
                    panic!(
                        "the launch waited {:?} for the whole baseline",
                        started.elapsed()
                    )
                });
        let returned_in = started.elapsed();
        assert!(
            returned_in < wait + std::time::Duration::from_secs(5),
            "the launch returned after {returned_in:?}"
        );
        // Every process sees a capture under way, and one that would record
        // the baseline itself (the daemon's `record_session`) leaves it be.
        let marker = load(&f.store, &f.session).await.unwrap().unwrap();
        assert_eq!(marker.status(), BaselineStatus::Capturing);
        record_start(&f.store, f.directory.path(), &f.session).await.unwrap();
        assert_eq!(
            load(&f.store, &f.session).await.unwrap().unwrap().status(),
            BaselineStatus::Capturing,
            "a second capture replaced the pending marker"
        );
        pending.finish().await.unwrap();
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert_eq!(inspection.status(), BaselineStatus::Ready);
        assert_eq!(inspection.repositories.len(), REPOSITORIES);
        // Which repositories finish within the wait depends on the host.
        assert!(
            inspection.repositories.iter().any(|repository| repository.after_launch),
            "no repository captured after the launch stopped waiting is marked"
        );
        fs::write(f.directory.path().join("repo-00/file"), "agent work\n").unwrap();
        f.finish().await;
        let diff = f.diff(true).await;
        assert!(diff.diff.contains("+agent work"), "{}", f.log.display());
    }

    /// A launch baseline whose capturing process ended before it published
    /// the baseline is reported as interrupted, never as still capturing or
    /// as an empty diff, and the session's end says why it is not recorded.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_interrupted_launch_baseline_is_reported_not_waited_for() {
        let f = Fixture::new().await;
        f.repo("repo");
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        let marker = serde_json::to_string(&Inspection {
            workspace: dunce::canonicalize(f.directory.path()).unwrap(),
            repositories: Vec::new(),
            session_id: f.session.clone(),
            finalized: false,
            retained: false,
            started_at: 0,
            pending_owner: Some(pid),
            baseline_error: None,
            abandon: Abandon::default(),
        })
        .unwrap();
        assert!(f.store.inspection_cas(&f.session, None, &marker).await.unwrap());
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            matches!(inspection.status(), BaselineStatus::Interrupted(_)),
            "{:?}",
            inspection.status()
        );
        let refused = record_end(&f.store, f.directory.path(), &f.session).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("no complete Git launch baseline"),
            "{refused:#}"
        );
    }

    /// Once the agent may be running, a launch capture re-reads every file
    /// of a repository whose index changed after the agent could start,
    /// instead of taking blobs from an index the agent may have written.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_capture_after_the_agent_started_does_not_trust_an_index_it_wrote() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        committed_files(&repo, 20).await;
        let launch = Launch::default();
        launch.start();
        // The agent stages a file: Git rewrites the index after the start.
        fs::write(repo.join("tracked-0"), "agent 0\n").unwrap();
        git(&repo, &["add", "--", "tracked-0"]).unwrap();
        new_process();
        let saved = capture_launch(f.directory.path(), &f.session, &launch).unwrap();
        assert!(saved.repositories[0].after_launch);
        assert_eq!(
            HASHED_FILES.with(std::cell::Cell::get),
            21,
            "the capture reused blobs from an index written after the agent could start"
        );
    }

    /// AH-IDLE-CPU: a repository captured after the agent may have started
    /// still takes its unchanged files from an index last written before the
    /// agent could start, as a capture within the launch wait does. Before,
    /// every after-launch capture re-hashed every file.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_capture_after_the_agent_started_trusts_an_index_older_than_it() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        committed_files(&repo, 20).await;
        new_process();
        let within_wait =
            capture_launch(f.directory.path(), &f.session, &Launch::default()).unwrap();
        let reused_within_wait = HASHED_FILES.with(std::cell::Cell::get);
        new_process();
        // committed_files waited 2 s after writing the index.
        let launch = Launch::started_at(std::time::SystemTime::now());
        let saved = capture_launch(f.directory.path(), &f.session, &launch).unwrap();
        assert!(saved.repositories[0].after_launch);
        assert_eq!(
            HASHED_FILES.with(std::cell::Cell::get),
            reused_within_wait,
            "the after-launch capture re-hashed files an index older than the agent describes"
        );
        assert!(
            reused_within_wait < 21,
            "the fixture's index was not reused at all"
        );
        assert_eq!(
            saved.repositories[0].start,
            within_wait.repositories[0].start
        );
    }

    /// An index rewritten while an after-launch capture lists it is not
    /// trusted, even though it predated the agent when it was first stamped.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_capture_does_not_trust_an_index_rewritten_while_listed() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        committed_files(&repo, 20).await;
        new_process();
        fn rewrite(index: &Path) {
            let repo = index.parent().and_then(Path::parent).unwrap();
            fs::write(repo.join("tracked-1"), "agent 1\n").unwrap();
            git(repo, &["add", "--", "tracked-1"]).unwrap();
        }
        INDEX_LISTED.with(|hook| hook.set(Some(rewrite)));
        let launch = Launch::started_at(std::time::SystemTime::now());
        let saved = capture_launch(f.directory.path(), &f.session, &launch);
        INDEX_LISTED.with(|hook| hook.set(None));
        assert!(saved.unwrap().repositories[0].after_launch);
        assert_eq!(
            HASHED_FILES.with(std::cell::Cell::get),
            21,
            "the capture reused blobs from an index rewritten while it was listed"
        );
    }

    /// A baseline captured within the launch wait is published before the
    /// launch returns, as without a wait, and no repository is marked as
    /// captured after launch.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_publishes_a_quick_baseline_before_it_returns() {
        let f = Fixture::new().await;
        f.repo("repo");
        let pending = record_start_for_launch(
            launch_store(&f),
            f.directory.path(),
            &f.session,
            std::time::Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(
            pending.is_none(),
            "the launch stopped waiting for a one-repository baseline"
        );
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert_eq!(inspection.repositories.len(), 1);
        assert!(!inspection.repositories[0].after_launch);
        let saved = f.store.inspection_load(&f.session).await.unwrap().unwrap();
        assert!(
            !saved.contains("after_launch"),
            "a repository captured before launch serialized the marker: {saved}"
        );
    }

    /// #672: a workspace's repositories are captured several at once, not one
    /// after another (on a workspace of 965 repositories the serial capture
    /// took 16 minutes).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_launch_captures_repositories_in_parallel() {
        if std::thread::available_parallelism().map_or(1, usize::from) < 2 {
            return; // One CPU: one worker is all the capture uses.
        }
        let f = Fixture::new().await;
        many_repositories(&f, 8, 200);
        let saved = capture_start(f.directory.path(), &f.session).unwrap();
        assert_eq!(saved.repositories.len(), 8);
        let most = MOST_CAPTURES_AT_ONCE.load(std::sync::atomic::Ordering::SeqCst);
        assert!(most > 1, "the repositories were captured one at a time");
    }

    /// Holds every capture in one workspace ([`CaptureHold`]) until dropped.
    struct HeldCaptures(PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl HeldCaptures {
        fn new(f: &Fixture, hold: CaptureHold) -> Self {
            let workspace = dunce::canonicalize(f.directory.path()).unwrap();
            let inside = std::sync::Arc::default();
            CAPTURE_HOLDS.lock().unwrap().push((
                workspace.clone(),
                hold,
                std::sync::Arc::clone(&inside),
            ));
            Self(workspace, inside)
        }
        /// How many captures are inside the hold right now.
        fn inside(&self) -> usize {
            self.1.load(std::sync::atomic::Ordering::SeqCst)
        }
        /// Wait up to `within` for every held capture to leave the hold.
        async fn all_left(&self, within: std::time::Duration) -> bool {
            let until = std::time::Instant::now() + within;
            while self.inside() > 0 && std::time::Instant::now() < until {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            self.inside() == 0
        }
    }
    impl Drop for HeldCaptures {
        fn drop(&mut self) {
            CAPTURE_HOLDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|(held, _, _)| *held != self.0);
        }
    }

    /// The stored launch baseline's status.
    async fn stored_status(f: &Fixture) -> BaselineStatus {
        load(&f.store, &f.session).await.unwrap().unwrap().status()
    }

    /// Sets `AH_SESSION_END_GIT_TIMEOUT_MS` until dropped. Its tests are
    /// serialized on `env`.
    struct EndBound;
    impl EndBound {
        fn set(ms: u64) -> Self {
            // SAFETY: serialized with the other tests that touch the environment.
            unsafe { std::env::set_var("AH_SESSION_END_GIT_TIMEOUT_MS", ms.to_string()) };
            Self
        }
    }
    impl Drop for EndBound {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            unsafe { std::env::remove_var("AH_SESSION_END_GIT_TIMEOUT_MS") };
        }
    }

    /// AH-EXIT-HANG (`specs/CLI/session.md` § "Bounded exit"): a launch
    /// baseline whose capture never completes, and ignores being told to
    /// stop, holds the session's end at most the end bound plus the grace it
    /// gives an abandoned step. On the unbounded wait this test fails by
    /// its own timeout.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn session_git_end_waits_for_a_hung_launch_baseline_at_most_the_end_bound() {
        let f = Fixture::new().await;
        f.repo("repo");
        let held = HeldCaptures::new(&f, CaptureHold::Forever);
        let pending = record_start_for_launch(
            launch_store(&f),
            f.directory.path(),
            &f.session,
            std::time::Duration::from_millis(50),
        )
        .await
        .unwrap()
        .expect("a held baseline finished within the launch wait");
        let bound = EndBound::set(500);
        let started = std::time::Instant::now();
        let finished =
            tokio::time::timeout(std::time::Duration::from_secs(20), pending.finish()).await;
        let waited = started.elapsed();
        drop(bound);
        drop(held);
        let Ok(finished) = finished else {
            panic!("the session's end waited {waited:?} for a launch baseline that never completes")
        };
        let error = finished.expect_err("a baseline that never completed reported success");
        assert!(
            format!("{error:#}").contains("abandoned"),
            "the error does not say the wait was abandoned: {error:#}"
        );
        // 500 ms bound, at most as much grace, and slack for a loaded host.
        assert!(
            waited < std::time::Duration::from_secs(4),
            "the session's end waited {waited:?} with a 500 ms bound"
        );
        // Recorded as failed, saying why, never left "still capturing" while
        // this (long-lived) process goes on.
        match stored_status(&f).await {
            BaselineStatus::Interrupted(reason) => {
                assert!(reason.contains("abandoned"), "{reason}");
            }
            status => panic!("an abandoned baseline is stored as {status:?}"),
        }
    }

    /// AH-EXIT-HANG: at the end bound a launch baseline capture that is
    /// still running is told to stop, and stops; the baseline is recorded as
    /// failed, never published partial.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn session_git_end_tells_a_running_launch_baseline_to_stop_at_the_end_bound() {
        let f = Fixture::new().await;
        f.repo("repo");
        let held = HeldCaptures::new(&f, CaptureHold::Each(std::time::Duration::from_secs(60)));
        let pending = record_start_for_launch(
            launch_store(&f),
            f.directory.path(),
            &f.session,
            std::time::Duration::from_millis(50),
        )
        .await
        .unwrap()
        .expect("a held baseline finished within the launch wait");
        let _bound = EndBound::set(500);
        let finished =
            tokio::time::timeout(std::time::Duration::from_secs(20), pending.finish()).await;
        let finished = finished.expect("the session's end waited past its bound");
        let error = finished.expect_err("an abandoned baseline reported success");
        assert!(is_abandoned(&error), "{error:#}");
        assert!(
            held.all_left(std::time::Duration::from_secs(5)).await,
            "the baseline capture was not told to stop: it is still running"
        );
        match stored_status(&f).await {
            BaselineStatus::Interrupted(reason) => {
                assert!(reason.contains("abandoned"), "{reason}");
            }
            status => panic!("an abandoned baseline is stored as {status:?}"),
        }
    }

    /// AH-EXIT-HANG: an end bound that runs out before any repository's end
    /// was captured records no end, leaving it to a later one, rather than
    /// finalizing an end with nothing in it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn session_git_end_that_captured_nothing_within_the_end_bound_is_not_finalized() {
        let f = Fixture::new().await;
        f.repo("repo");
        f.start().await;
        let held = HeldCaptures::new(&f, CaptureHold::Each(std::time::Duration::from_secs(60)));
        let _bound = EndBound::set(300);
        let ended = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            record_end(&f.store, f.directory.path(), &f.session),
        )
        .await
        .expect("the session's end capture ran past its bound");
        ended.unwrap();
        assert!(held.all_left(std::time::Duration::from_secs(5)).await);
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            !inspection.finalized,
            "an end with nothing captured was finalized"
        );
        drop(held);
        // A later end, given the time, records all of it.
        f.finish().await;
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(inspection.finalized);
        assert!(inspection.repositories.iter().all(|r| r.end.is_some()));
    }

    /// AH-EXIT-HANG: the end capture of a workspace that cannot be captured
    /// within the end bound (here forty repositories of one second each, at
    /// most eight at a time) stops when the bound runs out, records the
    /// repositories it captured, marks the rest abandoned, and returns. On the
    /// unbounded capture this test fails by its own timeout.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn session_git_end_capture_stops_at_the_end_bound_and_records_what_it_captured() {
        let f = Fixture::new().await;
        const REPOSITORIES: usize = 40;
        many_repositories(&f, REPOSITORIES, 1);
        f.start().await;
        for index in 0..REPOSITORIES {
            fs::write(
                f.directory.path().join(format!("repo-{index:02}/file")),
                "agent work\n",
            )
            .unwrap();
        }
        let _held = HeldCaptures::new(&f, CaptureHold::Each(std::time::Duration::from_secs(1)));
        let _bound = EndBound::set(2500);
        let started = std::time::Instant::now();
        let ended = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            record_end(&f.store, f.directory.path(), &f.session),
        )
        .await;
        let waited = started.elapsed();
        let Ok(ended) = ended else {
            panic!("the session's end capture ran {waited:?} with a 2.5 s bound")
        };
        ended.unwrap();
        assert!(
            waited < std::time::Duration::from_millis(2500 + 3000),
            "the session's end capture ran {waited:?} with a 2.5 s bound"
        );
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            inspection.finalized,
            "the end that was captured is not recorded"
        );
        let captured = inspection.repositories.iter().filter(|r| r.end.is_some()).count();
        let abandoned = inspection
            .repositories
            .iter()
            .filter(|r| {
                r.end.is_none()
                    && r.capture_error.as_deref().is_some_and(|error| error.contains("abandoned"))
            })
            .count();
        assert!(captured >= 1, "no repository's end was recorded");
        assert!(abandoned >= 1, "no repository is marked abandoned");
        assert_eq!(
            captured + abandoned,
            REPOSITORIES,
            "a repository is neither captured nor abandoned: {:?}",
            inspection.repositories
        );
        // What was captured is pinned, so it stays inspectable.
        inspection.verify_refs().expect("the captured ends were not pinned");
        // The session's diff names an abandoned repository as not captured,
        // as for any capture failure: never an empty or partial diff.
        let Err(refused) = inspection.diff(f.directory.path(), true) else {
            panic!("the diff of an end with abandoned repositories succeeded")
        };
        assert!(
            matches!(
                refused.downcast_ref::<IncompleteInspection>(),
                Some(IncompleteInspection::CaptureFailed(_))
            ),
            "{refused:#}"
        );
    }

    /// EXIT2 (pin 25 trial, `specs/CLI/session.md` "Capture cost"): the
    /// end of a many-repository workspace is captured several repositories
    /// at a time, as the baseline is, so it fits the end bound that a
    /// capture one after another would overrun. Here three repositories per
    /// worker take one second each: about three seconds in parallel, against
    /// a seven-second bound that a serial end (one second per repository)
    /// runs out of with most of them abandoned.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn session_git_end_of_many_slow_repositories_fits_the_end_bound() {
        let workers =
            std::thread::available_parallelism().map_or(1, usize::from).min(CAPTURE_WORKERS);
        // Fewer workers cannot show a parallel end within its bound; such a
        // host has nothing to observe here.
        if workers < 4 {
            return;
        }
        let f = Fixture::new().await;
        let repositories = 3 * workers;
        many_repositories(&f, repositories, 1);
        f.start().await;
        for index in 0..repositories {
            fs::write(
                f.directory.path().join(format!("repo-{index:02}/file")),
                "agent work\n",
            )
            .unwrap();
        }
        let _held = HeldCaptures::new(&f, CaptureHold::Each(std::time::Duration::from_secs(1)));
        let _bound = EndBound::set(7000);
        let started = std::time::Instant::now();
        let recorded = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            record_end_by(
                &f.store,
                f.directory.path(),
                &f.session,
                EndDeadline::from_env(),
            ),
        )
        .await
        .expect("the end ran past its bound and grace")
        .unwrap();
        let took = started.elapsed();
        assert_eq!(
            recorded.abandoned, 0,
            "{} of {repositories} one-second repositories were abandoned at a 7 s bound after \
             {took:?}: the end is not captured in parallel",
            recorded.abandoned
        );
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(inspection.finalized);
        assert_eq!(
            inspection.repositories.iter().filter(|r| r.end.is_some()).count(),
            repositories
        );
        assert!(took < std::time::Duration::from_secs(7), "{took:?}");
        let diff = inspection.diff(f.directory.path(), true).unwrap();
        assert_eq!(diff.files.len(), repositories, "{:?}", diff.files);
    }

    /// EXIT2: in the pin 25 trial the end captured what it could within its
    /// bound, but pinning and attributing it ran past the grace, and the
    /// whole end was reported as not recorded ("could not freeze the
    /// session's Git diff"). Attribution that runs out now stops without
    /// losing the end: it is finalized, pinned and diffable, and only the
    /// session's attribution is missing.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn session_git_end_whose_attribution_outruns_the_end_bound_is_still_recorded() {
        let f = Fixture::new().await;
        many_repositories(&f, 3, 1);
        f.start().await;
        fs::write(f.directory.path().join("repo-00/file"), "agent work\n").unwrap();
        let _held = HeldCaptures::new(
            &f,
            CaptureHold::AttributeEach(std::time::Duration::from_secs(60)),
        );
        // Long enough to capture three small repositories on a loaded host;
        // the attribution is held far longer, so it always runs out.
        let _bound = EndBound::set(5000);
        let started = std::time::Instant::now();
        let recorded = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            record_end_by(
                &f.store,
                f.directory.path(),
                &f.session,
                EndDeadline::from_env(),
            ),
        )
        .await
        .expect("the end ran past its bound and grace");
        let took = started.elapsed();
        let recorded = recorded.expect("an end whose attribution ran out was not recorded");
        assert!(recorded.attribution_abandoned);
        assert!(recorded.events.is_empty());
        // The bound, the grace (5 s) and some slack: far short of the 60 s
        // the attribution would take.
        assert!(took < std::time::Duration::from_secs(15), "{took:?}");
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(inspection.finalized);
        inspection.verify_refs().expect("the recorded end was not pinned");
        let diff = inspection.diff(f.directory.path(), true).unwrap();
        assert_eq!(diff.files.len(), 1, "{:?}", diff.files);
    }

    /// EXIT2: a repository nothing changed in since launch ends at its launch
    /// tree without writing an index or a tree again; one with an edited, a
    /// new or a deleted file is captured in full, and so is one that lost a
    /// file its launch had no fingerprint for (a symlink).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_end_of_an_unchanged_repository_is_its_launch_tree() {
        let f = Fixture::new().await;
        let names = ["same", "edited", "added", "deleted", "unlinked"];
        for name in names {
            committed_files(&f.repo(name), 3).await;
        }
        std::os::unix::fs::symlink("tracked-0", f.directory.path().join("unlinked/link")).unwrap();
        f.start().await;
        // The end runs in a later process, which reads the launch
        // fingerprints rather than this one's recent captures.
        new_process();
        let root = f.directory.path();
        fs::write(root.join("edited/tracked-1"), "edited\n").unwrap();
        fs::write(root.join("added/new"), "new\n").unwrap();
        fs::remove_file(root.join("deleted/tracked-1")).unwrap();
        fs::remove_file(root.join("unlinked/link")).unwrap();
        f.finish().await;
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        let unchanged = UNCHANGED_ENDS.lock().unwrap().clone();
        for repository in &inspection.repositories {
            let repo = dunce::canonicalize(root.join(&repository.path)).unwrap();
            let fast = unchanged.contains(&repo);
            if repository.path == Path::new("same") {
                assert!(fast, "the unchanged repository was captured in full");
                assert_eq!(repository.end.as_deref(), Some(repository.start.as_str()));
            } else {
                assert!(
                    !fast,
                    "{:?} changed but took its launch tree",
                    repository.path
                );
                assert_ne!(repository.end.as_deref(), Some(repository.start.as_str()));
            }
        }
        let diff = f.diff(true).await;
        let mut paths = diff.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "added/new",
                "deleted/tracked-1",
                "edited/tracked-1",
                "unlinked/link"
            ]
        );
    }

    /// A linked worktree of `repo` at `path`, on a new branch whose `file`
    /// differs from `repo`'s.
    fn linked_worktree(repo: &Path, path: &Path, branch: &str) {
        let added = command(repo)
            .env_remove("GIT_WORK_TREE")
            .args(["worktree", "add", "-q", "-b", branch])
            .arg(path)
            .reliable_output()
            .unwrap();
        assert!(added.status.success(), "{added:?}");
        fs::write(path.join("file"), format!("{branch} baseline\n")).unwrap();
        git(path, &["commit", "-qam", branch]).unwrap();
    }

    /// EXIT2, pin 25.1 trial: two linked worktrees of one repository in the
    /// workspace (sibling workspaces hold many) share one ref store. Each
    /// worktree's endpoints are pinned under its own refs: pinned at once
    /// they used to fail on each other's ref lock ("cannot lock ref
    /// .../start"), and pinned one after the other the second replaced the
    /// first's targets.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn session_git_linked_worktrees_of_one_repository_are_each_pinned() {
        let f = Fixture::new().await;
        let main = f.repo("main");
        let root = f.directory.path();
        for linked in ["linked-a", "linked-b"] {
            linked_worktree(&main, &root.join(linked), linked);
        }
        f.start().await;
        for name in ["main", "linked-a", "linked-b"] {
            fs::write(root.join(name).join("file"), format!("{name} work\n")).unwrap();
        }
        f.finish().await;
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert_eq!(
            inspection.repositories.len(),
            3,
            "{:?}",
            inspection.repositories
        );
        inspection
            .verify_refs()
            .expect("every worktree's endpoints are pinned under its own refs");
        let diff = f.diff(true).await;
        let mut paths = diff.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(paths, ["linked-a/file", "linked-b/file", "main/file"]);
    }

    /// EXIT2: a repository whose refs cannot be pinned (here a stale lock
    /// left on one of its refs) does not fail the session's end: the end is
    /// recorded, the other repositories are pinned, and that repository
    /// reads as unavailable rather than as an empty diff.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn session_git_end_records_the_others_when_one_repository_cannot_be_pinned() {
        let f = Fixture::new().await;
        let root = f.directory.path();
        f.repo("locked");
        f.repo("open");
        f.start().await;
        for name in ["locked", "open"] {
            fs::write(root.join(name).join("file"), format!("{name} work\n")).unwrap();
        }
        let workspace = dunce::canonicalize(root).unwrap();
        let lock = |name: &str, endpoint: &str| {
            let reference = ah_local_db::session_git_state::endpoint_ref(
                &workspace,
                &f.session,
                Path::new(name),
                endpoint,
            );
            workspace.join(name).join(".git").join(format!("{reference}.lock"))
        };
        let stale = lock("locked", "start");
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::write(&stale, "").unwrap();
        record_end(&f.store, root, &f.session)
            .await
            .expect("one repository's ref lock failed the whole end");
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(inspection.finalized);
        let end = |name: &str| {
            inspection
                .repositories
                .iter()
                .find(|repository| repository.path == Path::new(name))
                .and_then(|repository| repository.end.clone())
                .unwrap()
        };
        let pinned = |name: &str| {
            let reference = ah_local_db::session_git_state::endpoint_ref(
                &workspace,
                &f.session,
                Path::new(name),
                "end",
            );
            text(
                &workspace.join(name),
                &["rev-parse", "--verify", &reference],
            )
            .ok()
            .map(|oid| oid.trim().to_owned())
        };
        assert_eq!(
            pinned("open"),
            Some(end("open")),
            "the other repository was not pinned"
        );
        assert_eq!(pinned("locked"), None);
        let Err(refused) = inspection.diff(root, true) else {
            panic!("a diff with an unpinned repository succeeded")
        };
        assert!(
            matches!(
                refused.downcast_ref::<IncompleteInspection>(),
                Some(IncompleteInspection::Unavailable(_))
            ),
            "{refused:#}"
        );
    }

    /// AH-EXIT-HANG: a launch baseline whose producer dies wakes the session's
    /// end at once (no lost wakeup), and the baseline is reported as
    /// interrupted, never as still capturing.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn session_git_end_is_woken_when_the_launch_baseline_producer_dies() {
        let f = Fixture::new().await;
        f.repo("repo");
        let _held = HeldCaptures::new(&f, CaptureHold::Panic);
        let started = std::time::Instant::now();
        let launched = record_start_for_launch(
            launch_store(&f),
            f.directory.path(),
            &f.session,
            std::time::Duration::ZERO,
        )
        .await;
        if let Ok(Some(pending)) = launched {
            let finished =
                tokio::time::timeout(std::time::Duration::from_secs(20), pending.finish()).await;
            let Ok(finished) = finished else {
                panic!("the session's end was not woken when its baseline's producer died")
            };
            assert!(
                finished.is_err(),
                "a dead producer's baseline reported success"
            );
        } else {
            assert!(
                launched.is_err(),
                "a dead producer's baseline was published"
            );
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the dead producer was noticed after {:?}",
            started.elapsed()
        );
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            matches!(inspection.status(), BaselineStatus::Interrupted(_)),
            "{:?}",
            inspection.status()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_batches_large_repository_capture() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        let count = std::env::var("AH_INSPECTION_FILE_COUNT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2048);
        for index in 0..count {
            fs::write(repo.join(format!("file-{index}")), "batch data\n").unwrap();
        }
        GIT_COMMANDS.with(|count| count.set(0));
        let started = std::time::Instant::now();
        let inspection = capture_start(f.directory.path(), &f.session).unwrap();
        let commands = GIT_COMMANDS.with(std::cell::Cell::get);
        writeln!(
            fs::OpenOptions::new().append(true).open(&f.log).unwrap(),
            "files={count} commands={commands} duration={:?}",
            started.elapsed()
        )
        .unwrap();
        assert!(
            commands < 25,
            "capture spawned {commands} Git commands for {count} files"
        );
        let tree = &inspection.repositories[0].start;
        assert_eq!(
            text(&repo, &["ls-tree", "-r", "--name-only", tree]).unwrap().lines().count(),
            count + 1
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_agent_refs_and_replacements_cannot_rewrite_diff() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        fs::write(repo.join("file"), "frozen evidence\n").unwrap();
        f.finish().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        let repository = &saved.repositories[0];
        let end = repository.end.as_ref().unwrap();
        let retained = ah_local_db::session_git_state::endpoint_ref(
            &saved.workspace,
            &f.session,
            &repository.path,
            "end",
        );
        git(&repo, &["update-ref", &retained, &repository.start]).unwrap();
        assert!(
            saved.diff(f.directory.path(), true).is_err(),
            "changed private ref was trusted"
        );
        git(&repo, &["update-ref", &retained, end]).unwrap();
        // Neither replacements nor agent-controlled attributes can alter the
        // output rendered from the verified host repository.
        git(
            &repo,
            &[
                "update-ref",
                &format!("refs/replace/{end}"),
                &repository.start,
            ],
        )
        .unwrap();
        fs::write(repo.join(".git/info/attributes"), "* -diff\n").unwrap();
        assert!(f.diff(true).await.diff.contains("+frozen evidence"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_agent_objects_cannot_rewrite_diff() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        fs::write(repo.join("file"), "frozen evidence\n").unwrap();
        f.finish().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        let repository = &saved.repositories[0];
        let end = repository.end.as_ref().unwrap();
        // Keep the ref unchanged and replace the loose tree under its old
        // filename. Checking only OID syntax or ref targets cannot detect this.
        let object = |oid: &str| repo.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        fs::remove_file(object(end)).unwrap();
        fs::copy(object(&repository.start), object(end)).unwrap();
        assert!(
            saved.diff(f.directory.path(), true).is_err(),
            "corrupt object graph was trusted"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_conditional_publication_preserves_first_capture() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        let initial = f.store.inspection_load(&f.session).await.unwrap().unwrap();
        fs::write(repo.join("file"), "first end\n").unwrap();
        f.finish().await;
        let final_value = f.store.inspection_load(&f.session).await.unwrap().unwrap();
        assert!(!f.store.inspection_cas(&f.session, Some(&initial), &initial).await.unwrap());
        assert!(!f.store.inspection_cas(&f.session, None, &initial).await.unwrap());
        assert_eq!(
            f.store.inspection_load(&f.session).await.unwrap().unwrap(),
            final_value
        );
        fs::write(repo.join("file"), "later writer\n").unwrap();
        f.finish().await;
        assert!(f.diff(true).await.diff.contains("+first end"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_agent_manifest_cannot_erase_terminal_diff() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        fs::write(repo.join("file"), "host must report this\n").unwrap();
        f.finish().await;
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        let mut forged = serde_json::to_value(&inspection).unwrap();
        for repository in forged["repositories"].as_array_mut().unwrap() {
            repository["end"] = repository["start"].clone();
            repository["capture_error"] = serde_json::Value::Null;
        }
        forged["finalized"] = true.into();
        let legacy = f.directory.path().join(".ah/session-git");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(
            legacy.join(format!(
                "{}.json",
                ah_local_db::session_git_state::key(&f.session)
            )),
            serde_json::to_vec(&forged).unwrap(),
        )
        .unwrap();
        assert!(
            f.diff(true).await.diff.contains("+host must report this"),
            "agent rewrote the trusted endpoint"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn session_git_agent_lock_cannot_delay_finish() {
        use std::io::{BufRead, Read};
        use std::process::Stdio;
        if let Some(path) = std::env::var_os("AH_INSPECTION_LOCK_HELPER") {
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
                .unwrap();
            fs2::FileExt::lock_exclusive(&lock).unwrap();
            writeln!(std::io::stdout(), "LOCK_READY").unwrap();
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            return;
        }
        let f = Fixture::new().await;
        f.repo("repo");
        f.start().await;
        let legacy = f.directory.path().join(".ah/session-git");
        fs::create_dir_all(&legacy).unwrap();
        let path = legacy.join(format!(
            "{}.lock",
            ah_local_db::session_git_state::key(&f.session)
        ));
        let mut agent = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_git::tests::session_git_agent_lock_cannot_delay_finish",
                "--nocapture",
            ])
            .env("AH_INSPECTION_LOCK_HELPER", &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(fs::File::create(&f.log).unwrap()))
            .spawn()
            .unwrap();
        let mut output = std::io::BufReader::new(agent.stdout.take().unwrap());
        loop {
            let mut line = String::new();
            assert_ne!(
                output.read_line(&mut line).unwrap(),
                0,
                "lock helper exited before acquiring lock"
            );
            if line.trim().ends_with("LOCK_READY") {
                break;
            }
        }
        // A backstop, not a budget. What this case proves is an ordering: the
        // helper still holds the lock for the whole of `record_end`, because the
        // release byte below is only written afterwards. If settlement really did
        // wait on the agent's lock it would never return and this would trip; how
        // long it takes otherwise is the host's business, not the lock's, and a
        // 2s budget here failed on a contended runner while the property held.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            record_end(&f.store, f.directory.path(), &f.session),
        )
        .await;
        agent.stdin.take().unwrap().write_all(b"x").unwrap();
        assert!(agent.wait().unwrap().success());
        assert!(result.is_ok(), "agent lock stalled host settlement");
        result.unwrap().unwrap();
        assert!(!path.exists(), "legacy artifact was not removed");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_removed_member_reports_failure_and_preserves_other_captures() {
        let f = Fixture::new().await;
        let removed = f.repo("removed");
        let kept = f.repo("kept");
        f.start().await;
        fs::remove_dir_all(removed).unwrap();
        fs::write(kept.join("file"), "changed\n").unwrap();
        let live = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            live.diff(f.directory.path(), false)
                .err()
                .unwrap()
                .to_string()
                .contains("removed: capture failed at end")
        );
        f.finish().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            saved
                .diff(f.directory.path(), true)
                .err()
                .unwrap()
                .to_string()
                .contains("removed: capture failed at end")
        );
        assert_eq!(
            saved.terminal_content("kept/file").unwrap().unwrap(),
            b"changed\n"
        );
        // Replaying settlement must not capture repositories from a later session.
        f.repo("later");
        f.finish().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(!saved.repositories.iter().any(|repo| repo.path.starts_with("later")));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_missing_member_metadata_does_not_capture_parent() {
        let f = Fixture::new().await;
        let root = f.repo("");
        let member = f.repo("member");
        f.start().await;
        fs::remove_dir_all(member.join(".git")).unwrap();
        fs::write(root.join("file"), "root change\n").unwrap();
        fs::write(member.join("file"), "former member change\n").unwrap();
        f.finish().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            saved
                .diff(f.directory.path(), true)
                .err()
                .unwrap()
                .to_string()
                .contains("member: capture failed at end")
        );
        assert_eq!(
            saved.terminal_content("file").unwrap().unwrap(),
            b"root change\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_bad_member_does_not_block_start() {
        let f = Fixture::new().await;
        let kept = f.repo("kept");
        let outside = Fixture::new().await;
        let external = outside.repo("external");
        std::os::unix::fs::symlink(external, f.directory.path().join("escape")).unwrap();
        f.start().await;
        fs::write(kept.join("file"), "changed\n").unwrap();
        f.finish().await;
        assert_eq!(f.diff(true).await.files[0].path, "kept/file");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_new_nested_repository_is_all_added() {
        let f = Fixture::new().await;
        f.repo("parent");
        f.start().await;
        f.repo("parent/new");
        assert!(
            f.diff(false)
                .await
                .files
                .iter()
                .any(|file| file.path == "parent/new/file" && file.status == "added")
        );
        f.finish().await;
        assert!(
            f.diff(true)
                .await
                .files
                .iter()
                .any(|file| file.path == "parent/new/file" && file.status == "added")
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_overlapping_in_place_sessions_share_attribution() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        fs::write(repo.join("before_second"), "first session in flight\n").unwrap();
        let second = uuid::Uuid::new_v4().to_string();
        ah_local_db::models::test_insert_minimal_session_row(
            f.db.pool(),
            &second,
            ah_local_db::TenantContext::default().org_id().as_str(),
        )
        .await
        .unwrap();
        record_start(&f.store, f.directory.path(), &second).await.unwrap();
        fs::write(repo.join("overlap"), "shared interval\n").unwrap();
        f.finish().await;
        record_end(&f.store, f.directory.path(), &second).await.unwrap();
        let other = load(&f.store, &second)
            .await
            .unwrap()
            .unwrap()
            .diff(f.directory.path(), true)
            .unwrap();
        assert!(f.diff(true).await.files.iter().any(|file| file.path == "repo/overlap"));
        assert!(other.files.iter().any(|file| file.path == "repo/overlap"));
        assert!(!other.files.iter().any(|file| file.path == "repo/before_second"));
        f.store.delete(&second).await.unwrap();
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_live_cache_and_state_cleanup() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        assert!(!f.directory.path().join(".ah/session-git").exists());
        assert!(f.diff(false).await.files.is_empty());
        fs::write(repo.join("file"), "changed\n").unwrap();
        assert!(
            f.diff(false).await.files.is_empty(),
            "live GET must reuse recent capture"
        );
        f.finish().await;
        assert_eq!(
            f.diff(true).await.files.len(),
            1,
            "terminal capture bypasses cache"
        );
        f.store.delete(&f.session).await.unwrap();
        assert!(load(&f.store, &f.session).await.unwrap().is_none());
        assert!(text(&repo, &["for-each-ref", "refs/ah/session-git"]).unwrap().is_empty());
        assert!(!f.directory.path().join(".ah/session-git").exists());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_rejects_repository_filter_execution() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        git(
            &repo,
            &[
                "config",
                "filter.attack.clean",
                "touch filter-executed; cat",
            ],
        )
        .unwrap();
        git(&repo, &["config", "filter.attack.required", "true"]).unwrap();
        fs::write(repo.join(".gitattributes"), "*.large filter=attack\n").unwrap();
        f.start().await;
        fs::write(repo.join("asset.large"), "full asset bytes\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        f.finish().await;
        assert!(
            !repo.join("filter-executed").exists(),
            "inspection executed agent-selected code"
        );
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert_eq!(
            inspection.terminal_content("repo/asset.large").unwrap().unwrap(),
            b"full asset bytes\n"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_terminal_requires_finalized_manifest() {
        let f = Fixture::new().await;
        f.repo("repo");
        f.start().await;
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            inspection.diff(f.directory.path(), true).is_err(),
            "unfinished terminal capture must not report no changes"
        );
    }
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_lfs_is_native_and_never_stores_full_content() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        git(
            &repo,
            &["config", "filter.lfs.process", "touch lfs-executed; exit 1"],
        )
        .unwrap();
        git(&repo, &["config", "filter.lfs.required", "true"]).unwrap();
        fs::write(repo.join(".gitattributes"), "*.large filter=lfs\n").unwrap();
        f.start().await;
        let bytes = vec![42u8; 1024 * 1024];
        fs::write(repo.join("asset.large"), &bytes).unwrap();
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{:x}\nsize {}\n",
            Sha256::digest(&bytes),
            bytes.len()
        );
        fs::write(repo.join("existing.large"), &pointer).unwrap();
        let extended = pointer.replace(
            "oid sha256:",
            &format!("ext-0-example sha256:{}\noid sha256:", "a".repeat(64)),
        );
        fs::write(repo.join("extended.large"), &extended).unwrap();
        fs::write(repo.join("empty.large"), "").unwrap();
        f.finish().await;
        assert!(!repo.join("lfs-executed").exists());
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        for path in ["repo/asset.large", "repo/existing.large"] {
            assert_eq!(
                inspection.terminal_content(path).unwrap().unwrap(),
                pointer.as_bytes()
            );
        }
        assert_eq!(
            inspection.terminal_content("repo/extended.large").unwrap().unwrap(),
            extended.as_bytes()
        );
        assert!(inspection.terminal_content("repo/empty.large").unwrap().unwrap().is_empty());
        let full_oid = text(&repo, &["hash-object", "--no-filters", "asset.large"]).unwrap();
        assert!(
            !command(&repo)
                .args(["cat-file", "-e", full_oid.trim()])
                .reliable_output()
                .unwrap()
                .status
                .success(),
            "full LFS bytes entered object DB"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_index_flags_and_split_index_cannot_hide_edits() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = Fixture::new().await;
            let repo = f.repo("repo");
            git(&repo, &["update-index", "--split-index"]).unwrap();
            git(&repo, &["update-index", flag, "file"]).unwrap();
            let index = fs::read(repo.join(".git/index")).unwrap();
            f.start().await;
            fs::write(repo.join("file"), "hidden change\n").unwrap();
            f.finish().await;
            assert!(f.diff(true).await.diff.contains("+hidden change"));
            assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_workspace_scopes_reused_session_ids() {
        let first = Fixture::new().await;
        let mut second = Fixture::new().await;
        second.session = first.session.clone();
        ah_local_db::models::test_insert_minimal_session_row(
            second.db.pool(),
            &second.session,
            ah_local_db::TenantContext::default().org_id().as_str(),
        )
        .await
        .unwrap();
        let repo = first.repo("repo");
        second.repo("repo");
        first.start().await;
        second.start().await;
        fs::write(repo.join("file"), "first workspace\n").unwrap();
        first.finish().await;
        second.finish().await;
        assert!(first.diff(true).await.diff.contains("+first workspace"));
        assert!(second.diff(true).await.files.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_cross_home_processes_share_manifest() {
        if let Ok(action) = std::env::var("AH_SESSION_GIT_TEST_ACTION") {
            let workspace =
                PathBuf::from(std::env::var_os("AH_SESSION_GIT_TEST_WORKSPACE").unwrap());
            let session = std::env::var("AH_SESSION_GIT_TEST_SESSION").unwrap();
            let db = ah_local_db::Database::open_sqlite_path(
                &PathBuf::from(std::env::var_os("AH_SESSION_GIT_TEST_DATABASE").unwrap()),
                &Default::default(),
            )
            .await
            .unwrap();
            let store =
                ah_local_db::SessionStore::new(db.pool(), &ah_local_db::TenantContext::default());
            match action.as_str() {
                "start" => record_start(&store, &workspace, &session).await.unwrap(),
                "finish" => {
                    record_end(&store, &workspace, &session).await.unwrap();
                }
                _ => panic!("unknown helper action"),
            }
            return;
        }
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        for action in ["start", "finish"] {
            let home = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session_git::tests::session_git_cross_home_processes_share_manifest",
                    "--nocapture",
                ])
                .env("AH_HOME", home.path())
                .env(
                    "AH_SESSION_GIT_TEST_DATABASE",
                    f.host.path().join("host.sqlite"),
                )
                .env("AH_SESSION_GIT_TEST_ACTION", action)
                .env("AH_SESSION_GIT_TEST_WORKSPACE", f.directory.path())
                .env("AH_SESSION_GIT_TEST_SESSION", &f.session)
                .reliable_output()
                .unwrap();
            fs::OpenOptions::new()
                .append(true)
                .open(&f.log)
                .unwrap()
                .write_all(&output.stderr)
                .unwrap();
            assert!(output.status.success(), "{}", f.log.display());
            if action == "start" {
                fs::write(repo.join("file"), "different home\n").unwrap();
            }
        }
        assert!(f.diff(true).await.diff.contains("+different home"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_state_survives_status_writes_and_dies_with_row() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        f.finish().await;
        let before = f.store.inspection_load(&f.session).await.unwrap();
        let record = f.store.get(&f.session).await.unwrap().unwrap();
        f.store.insert(&record).await.unwrap();
        assert_eq!(f.store.inspection_load(&f.session).await.unwrap(), before);
        f.store.delete(&f.session).await.unwrap();
        assert!(f.store.inspection_load(&f.session).await.unwrap().is_none());
        assert!(text(&repo, &["for-each-ref", "refs/ah/session-git"]).unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn session_git_live_capture_lock_is_scoped_to_session() {
        let first = Fixture::new().await;
        first.repo("repo");
        first.start().await;
        let second = Fixture::new().await;
        second.repo("repo");
        second.start().await;
        let slot = live_capture(first.directory.path(), &first.session).unwrap();
        let held = slot.slot.lock().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &slot,
            &live_capture(first.directory.path(), &first.session).unwrap()
        ));
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let diff = tokio::runtime::Runtime::new().unwrap().block_on(second.diff(false));
            send.send(diff.files.len()).unwrap();
        });
        let completed = receive.recv_timeout(std::time::Duration::from_secs(5));
        drop(held);
        worker.join().unwrap();
        assert_eq!(
            completed.unwrap(),
            0,
            "another session must not wait for this capture"
        );
    }

    /// A capture still running at the answer deadline is answered as
    /// [`CaptureInProgress`], not waited for; it keeps running, and the next
    /// request is answered from it once it finishes, however long after.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn session_git_live_capture_past_its_deadline_is_in_progress_then_reused() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        fs::write(repo.join("file"), "changed\n").unwrap();
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        let slot = live_capture(f.directory.path(), &f.session).unwrap();
        let workspace = f.directory.path().to_path_buf();
        // A capture is running and has not finished: the slot says so, and
        // nothing will publish until the test starts the worker below.
        slot.slot.lock().unwrap().running = true;
        let started = std::time::Instant::now();
        let error = inspection
            .live_diff(&workspace, std::time::Duration::from_millis(300))
            .err()
            .expect("a capture past its deadline is refused");
        assert!(
            error.downcast_ref::<CaptureInProgress>().is_some(),
            "a capture past its deadline must be in progress, got {error:#}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "the refusal must come at the deadline, not after a cache-lock wait"
        );
        // The running capture finishes after every request gave up on it.
        inspection.spawn_live_capture(&slot, &workspace).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while slot.slot.lock().unwrap().running {
            assert!(
                std::time::Instant::now() < deadline,
                "the capture never finished"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Past the two-second reuse window only the uncollected capture is
        // reusable; a zero deadline proves no new capture was awaited.
        std::thread::sleep(LIVE_REUSE + std::time::Duration::from_millis(200));
        let diff = inspection.live_diff(&workspace, std::time::Duration::ZERO).unwrap();
        assert_eq!(diff.files.len(), 1, "the background capture's result");
        assert!(
            inspection
                .live_diff(&workspace, std::time::Duration::ZERO)
                .err()
                .expect("refused")
                .downcast_ref::<CaptureInProgress>()
                .is_some(),
            "a collected capture older than the reuse window is not reused"
        );
    }

    /// PLB-AREQ7: a read the hub relays for a daemon (`relayed`) during a live capture
    /// is refused at once, not after the 10 s answer deadline, so the hub's short
    /// relay timeout is never hit by a capture that is still running.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn session_git_relayed_read_during_a_capture_is_refused_at_once() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        fs::write(repo.join("file"), "changed\n").unwrap();
        let inspection = load(&f.store, &f.session).await.unwrap().unwrap();
        let slot = live_capture(f.directory.path(), &f.session).unwrap();
        let workspace = f.directory.path().to_path_buf();
        // A capture is running and never finishes within this test.
        slot.slot.lock().unwrap().running = true;

        let started = std::time::Instant::now();
        let outcome = relayed(blocking_read(move || inspection.diff(&workspace, false)))
            .await
            .expect("the blocking read ran");
        let elapsed = started.elapsed();

        let error = outcome.err().expect("a relayed read during a capture is refused");
        assert!(
            error.downcast_ref::<CaptureInProgress>().is_some(),
            "a relayed read during a capture must be in progress, got {error:#}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(4),
            "the refusal must be at once, not after the answer deadline; took {elapsed:?}"
        );
    }

    /// A host cache lock that stays busy past its wait is the retryable
    /// [`CaptureInProgress`], never an internal error.
    #[test]
    #[serial_test::parallel(env)]
    fn session_git_busy_cache_lock_is_in_progress() {
        let cache = std::sync::Mutex::new(());
        let _held = cache.lock().unwrap();
        let error = std::thread::scope(|scope| {
            scope.spawn(|| cache_lock(&cache).map(|_| ()).unwrap_err()).join().unwrap()
        });
        assert!(
            error.downcast_ref::<CaptureInProgress>().is_some(),
            "got {error:#}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_database_deletion_removes_refs_without_rest_store() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        // Let the files age so the launch records (and pins) its fingerprints.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        f.start().await;
        f.finish().await;
        // Only the unix-only fingerprint assertion below reads it.
        #[cfg_attr(not(unix), allow(unused_variables))]
        let pinned = text(
            &repo,
            &["for-each-ref", "--format=%(refname)", "refs/ah/session-git"],
        )
        .unwrap();
        // Only Unix has the stat fingerprint a launch records.
        #[cfg(unix)]
        assert!(
            pinned.lines().any(|name| name.ends_with("/stat")),
            "the launch fingerprints are pinned: {pinned}"
        );
        let db = &f.db;
        let tenant = ah_local_db::TenantContext::default();
        sqlx::query("UPDATE sessions SET workspace_path = ? WHERE id = ?")
            .bind(f.directory.path().to_str().unwrap())
            .bind(&f.session)
            .execute(db.pool())
            .await
            .unwrap();
        ah_local_db::SessionStore::new(db.pool(), &tenant)
            .delete(&f.session)
            .await
            .unwrap();
        assert!(load(&f.store, &f.session).await.unwrap().is_none());
        assert!(text(&repo, &["for-each-ref", "refs/ah/session-git"]).unwrap().is_empty());
    }
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_retains_index_modes_when_filemode_is_disabled() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        git(&repo, &["config", "core.filemode", "false"]).unwrap();
        git(&repo, &["update-index", "--chmod=+x", "file"]).unwrap();
        f.start().await;
        let saved = load(&f.store, &f.session).await.unwrap().unwrap();
        assert!(
            text(&repo, &["ls-tree", &saved.repositories[0].start, "file"])
                .unwrap()
                .starts_with("100755 ")
        );
    }
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_git_nested_workspace_metadata_is_not_a_user_change() {
        let f = Fixture::new().await;
        let repo = f.repo("repo");
        f.start().await;
        let child = uuid::Uuid::new_v4().to_string();
        ah_local_db::models::test_insert_minimal_session_row(
            f.db.pool(),
            &child,
            ah_local_db::TenantContext::default().org_id().as_str(),
        )
        .await
        .unwrap();
        record_start(&f.store, &repo, &child).await.unwrap();
        record_end(&f.store, &repo, &child).await.unwrap();
        f.finish().await;
        assert!(
            f.diff(true).await.files.is_empty(),
            "nested workspace inspection state leaked into the session diff"
        );
        f.store.delete(&child).await.unwrap();
    }
}
