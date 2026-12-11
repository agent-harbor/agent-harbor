// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hand-over record: how `activate-installed-version` (the coordinator)
//! and the `--upgrade-from` successor daemon agree on whether a hot upgrade
//! has passed its point of no return.
//!
//! The hand-over has exactly one irreversible step: the successor asking the
//! predecessor to drain (SIGTERM on Unix, a console control event on Windows).
//! A predecessor that has received it is committed to shutting down — no
//! released build can resume serving afterwards — so:
//!
//! * **Before commit** the coordinator may abort at any time. It kills the
//!   successor, and the predecessor, never signalled, keeps serving with its
//!   PID file intact. The successor does nothing before commit that the
//!   predecessor could observe: no PID-file or socket change and no database
//!   migration (`specs/Daemon-Hot-Upgrades.md` § Phase 1).
//! * **After commit** nobody gives up. The successor waits for the predecessor
//!   with a bounded drain and then forces it out, and the coordinator waits for
//!   the successor to take over instead of killing it.
//!
//! Before this record existed the coordinator could not tell the two apart and
//! killed a committed successor at its readiness deadline, which left a
//! predecessor that had already closed its listeners running with no successor
//! (issue `2026-10-28-hot-upgrade-handover-times-out-under-load`).
//!
//! The record is `<pid file>.handover`, a small JSON file next to the PID file.
//! Every read-modify-write of it happens under an exclusive `flock` on
//! `<pid file>.handover-lock`, so "commit and signal" in the successor and
//! "abort unless committed" in the coordinator are atomic with respect to each
//! other: either the successor signals the predecessor, or the coordinator's
//! abort is recorded first and the successor never does.
//!
//! `committed` is recorded only *after* the drain signal was delivered. While
//! the signal is being sent the record reads `signalling`: a coordinator that
//! reads it without the lock neither publishes the activation pointer (the
//! predecessor may not have been asked to drain) nor kills the successor (it
//! may have been). If the signal fails (`kill()` returning `EPERM`, say) the
//! successor records `failed-before-commit` under the same lock, so no reader
//! ever sees `committed` for a predecessor that keeps serving.
//!
//! The record names the successor pid. A coordinator only acts on a record
//! naming the successor it spawned, so a stale record from an earlier
//! hand-over is ignored. A successor that predates this protocol never writes
//! one; the coordinator then falls back to inferring commit from the
//! predecessor's PID file and liveness (see `daemon::upgrade`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

/// How long either side waits for the hand-over lock. Holders keep it only for
/// a read, a small write and (in the successor) one `kill`, so contention is
/// momentary; the bound only stops a wedged filesystem from hanging a
/// hand-over forever.
const HANDOVER_LOCK_WAIT: Duration = Duration::from_secs(10);

/// Where the hand-over has got to, as last recorded by either side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandoverPhase {
    /// The successor is initialising; the predecessor has not been signalled.
    Preparing,
    /// The coordinator gave up before commit. The successor must not signal
    /// the predecessor, which keeps serving.
    Aborted,
    /// The successor failed before commit (for example adoption validation)
    /// and exits; the predecessor was never signalled. Also recorded when the
    /// drain signal itself failed.
    FailedBeforeCommit,
    /// In doubt: the successor, holding the hand-over lock, is sending the
    /// drain signal. It records `committed` once the signal was delivered and
    /// `failed-before-commit` if it failed, under the same lock, so a record
    /// stays here only if the successor died in between, or could not record
    /// the outcome. A coordinator must neither kill the successor (the signal
    /// may have been delivered) nor treat the hand-over as committed (it may
    /// not have been) while it reads this.
    Signalling,
    /// The predecessor has been asked to drain (the signal was delivered).
    /// Point of no return.
    Committed,
    /// The successor is waiting for the predecessor to release the PID file,
    /// the instance lock and its listeners.
    Draining,
    /// The predecessor is gone; the successor is completing its cold start
    /// (database migrations, socket binds) before publishing its PID file.
    Starting,
    /// The successor has published its PID file and is serving.
    Serving,
    /// The successor exited after commit without publishing its PID file.
    FailedAfterCommit,
}

impl HandoverPhase {
    /// Whether the predecessor has been asked to drain: the signal was
    /// delivered. `signalling` is not committed (see [`Self::Signalling`]).
    pub fn is_committed(self) -> bool {
        matches!(
            self,
            Self::Committed
                | Self::Draining
                | Self::Starting
                | Self::Serving
                | Self::FailedAfterCommit
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Aborted => "aborted",
            Self::FailedBeforeCommit => "failed-before-commit",
            Self::Signalling => "signalling",
            Self::Committed => "committed",
            Self::Draining => "draining",
            Self::Starting => "starting",
            Self::Serving => "serving",
            Self::FailedAfterCommit => "failed-after-commit",
        }
    }
}

/// The persisted hand-over record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HandoverRecord {
    pub successor_pid: u32,
    pub predecessor_pid: u32,
    pub phase: HandoverPhase,
    /// Wall-clock milliseconds since the Unix epoch of the last update.
    pub updated_at_ms: i64,
    /// Free-form detail for reports (the drain sub-phase, a failure reason).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl HandoverRecord {
    /// Whether this record belongs to the hand-over from `predecessor_pid` to
    /// `successor_pid`. Both pids are compared: a stale record of an earlier
    /// hand-over (a crashed successor, an earlier attempt) only matches if
    /// *both* pids were recycled into the same pair, so it can neither make a
    /// new successor look committed nor make it look aborted.
    pub(crate) fn names(&self, successor_pid: u32, predecessor_pid: u32) -> bool {
        self.successor_pid == successor_pid && self.predecessor_pid == predecessor_pid
    }
}

/// `<pid file>.handover`.
pub(crate) fn handover_record_path(pid_file: &Path) -> PathBuf {
    pid_file.with_extension("pid.handover")
}

fn handover_lock_path(pid_file: &Path) -> PathBuf {
    pid_file.with_extension("pid.handover-lock")
}

/// Exclusive hand-over lock; released on drop.
struct HandoverLock {
    _file: fs::File,
}

fn acquire_handover_lock(pid_file: &Path) -> Result<HandoverLock> {
    use fs2::FileExt;

    let path = handover_lock_path(pid_file);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating parent of {}", path.display()))?;
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening hand-over lock {}", path.display()))?;
    let deadline = Instant::now() + HANDOVER_LOCK_WAIT;
    loop {
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(HandoverLock { _file: file }),
            Err(err) if is_contention(&err) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("locking hand-over lock {}", path.display()));
            }
        }
    }
}

fn is_contention(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::WouldBlock
        || err.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

/// Read the record, if any. An unreadable or malformed record reads as absent:
/// it can only come from a crashed writer of an earlier hand-over, and every
/// decision below treats "no record for this successor" conservatively.
pub(crate) fn read_handover_record(pid_file: &Path) -> Option<HandoverRecord> {
    let path = handover_record_path(pid_file);
    let raw = fs::read(&path).ok()?;
    match serde_json::from_slice(&raw) {
        Ok(record) => Some(record),
        Err(err) => {
            debug!(path = %path.display(), %err, "ignoring malformed hand-over record");
            None
        }
    }
}

/// The successor of a hand-over in progress for `pid_file`: the record names a
/// successor that is alive, in a phase before `serving` (`preparing` to
/// `starting`). `None` when there is no record, the hand-over ended (served,
/// aborted or failed) or its successor is gone.
///
/// The per-user startup service asks this before it takes the instance lock:
/// it never becomes a second candidate daemon beside a hand-over
/// (`specs/Auto-Daemonization.md` § Toggling afterwards, "A hand-over in
/// progress"). Liveness, not age, decides: a record left by a successor that
/// died names a dead pid.
pub(crate) fn handover_in_progress(pid_file: &Path) -> Option<u32> {
    let record = read_handover_record(pid_file)?;
    let under_way = matches!(
        record.phase,
        HandoverPhase::Preparing
            | HandoverPhase::Signalling
            | HandoverPhase::Committed
            | HandoverPhase::Draining
            | HandoverPhase::Starting
    );
    (under_way && super::is_pid_alive(record.successor_pid)).then_some(record.successor_pid)
}

/// Whether this daemon, `own_pid`, is being drained for a hand-over: the
/// hand-over record beside `pid_file` names it as the predecessor, and the
/// successor has asked it to drain or is about to (`signalling`, which the
/// successor records before it sends the drain signal) or has committed.
///
/// The shutdown sequence asks this to decide what it tells the fleet: a
/// daemon drained for a hand-over says nothing to its servers
/// (`specs/Auto-Daemonization.md` § Automatic fleet enrollment, step 4).
/// A record of an earlier hand-over cannot name this process as the
/// predecessor unless its pid was recycled, and then only for a shutdown
/// that the record's successor caused or a later one with the same pid; the
/// worst a stale match does is let the server time the executor out instead
/// of hearing a `Goodbye`.
pub(crate) fn drained_for_handover(pid_file: &Path, own_pid: u32) -> bool {
    read_handover_record(pid_file).is_some_and(|record| {
        record.predecessor_pid == own_pid
            && (record.phase == HandoverPhase::Signalling || record.phase.is_committed())
    })
}

fn write_handover_record(pid_file: &Path, record: &HandoverRecord) -> Result<()> {
    let path = handover_record_path(pid_file);
    let tmp = path.with_extension(format!("handover.tmp.{}", std::process::id()));
    {
        let mut file =
            fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(&serde_json::to_vec(record)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("syncing {}", tmp.display()))?;
    }
    fs::rename(&tmp, &path)
        .with_context(|| format!("renaming {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Test hook (`AH_DAEMON_UPGRADE_FAULT=commit-unrecorded`): once the drain
/// signal was delivered, every record the successor writes fails, as it would
/// if the record became unwritable mid-hand-over (a full disk, say). The
/// record then stays `signalling` while the successor takes over regardless:
/// the in-doubt state the coordinator resolves by observing the predecessor
/// let go (`daemon::upgrade`).
fn should_fail_records_after_signal() -> bool {
    matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("commit-unrecorded")
    )
}

/// The successor's handle on the record.
#[derive(Debug, Clone)]
pub struct SuccessorHandover {
    pid_file: PathBuf,
    successor_pid: u32,
    predecessor_pid: u32,
}

impl SuccessorHandover {
    pub fn new(pid_file: &Path, predecessor_pid: u32) -> Self {
        Self {
            pid_file: pid_file.to_path_buf(),
            successor_pid: std::process::id(),
            predecessor_pid,
        }
    }

    /// Record the start of preparation. Best effort: a successor that cannot
    /// write the record still hands over, and the coordinator then treats it
    /// as a successor that predates the protocol.
    pub fn begin(&self) {
        self.record(HandoverPhase::Preparing, None);
    }

    /// Record `phase` under the lock, unless the coordinator has already
    /// aborted this successor (an abort is final). Best effort; failures are
    /// logged.
    pub fn record(&self, phase: HandoverPhase, detail: Option<String>) {
        let result = (|| -> Result<()> {
            let _lock = acquire_handover_lock(&self.pid_file)?;
            if self.aborted_by_coordinator() {
                return Ok(());
            }
            if phase.is_committed() && should_fail_records_after_signal() {
                bail!("test hook: the hand-over record cannot be written after the drain signal");
            }
            write_handover_record(&self.pid_file, &self.make(phase, detail))
        })();
        if let Err(err) = result {
            warn!(phase = phase.as_str(), error = %err, "could not update the hand-over record");
        }
    }

    /// The point of no return. Under the lock, held throughout:
    ///
    /// 1. refuse if the coordinator has aborted this successor;
    /// 2. record `signalling` (in doubt), so that a coordinator reading the
    ///    record, or one that finds it after this process died mid-way, never
    ///    kills a successor whose signal may have been delivered;
    /// 3. run `signal` (which asks the predecessor to drain);
    /// 4. record `committed` if it was delivered, `failed-before-commit` if it
    ///    failed: the predecessor was not asked to drain and keeps serving.
    ///
    /// `committed` is therefore never visible for a predecessor that was not
    /// signalled, so the coordinator cannot publish the activation pointer
    /// while the old daemon goes on serving.
    ///
    /// Once the signal was delivered this returns `Ok` even if `committed`
    /// cannot be recorded: the predecessor is draining, so this process must
    /// take over regardless. The coordinator then reads `signalling` until the
    /// successor records a later phase (`draining`, `starting`, `serving`), and
    /// treats the predecessor letting go of its PID file meanwhile as proof
    /// that the signal was delivered (`daemon::upgrade`).
    pub fn commit(&self, signal: impl FnOnce() -> Result<()>) -> Result<()> {
        let _lock = acquire_handover_lock(&self.pid_file)
            .context("taking the hand-over lock to commit the hot upgrade")?;
        if self.aborted_by_coordinator() {
            bail!(
                "the activation coordinator aborted this hand-over before commit; predecessor daemon pid {} was not signalled and keeps serving",
                self.predecessor_pid
            );
        }
        // Not signalled yet: failing to record the attempt fails the hand-over
        // before commit, with the predecessor untouched.
        write_handover_record(&self.pid_file, &self.make(HandoverPhase::Signalling, None))
            .context("recording that the successor is asking the predecessor to drain")?;
        if let Err(err) = signal() {
            let detail = format!(
                "asking predecessor daemon pid {} to drain failed, so it was not signalled and keeps serving: {err:#}",
                self.predecessor_pid
            );
            if let Err(write_err) = write_handover_record(
                &self.pid_file,
                &self.make(HandoverPhase::FailedBeforeCommit, Some(detail)),
            ) {
                // The record stays `signalling`: in doubt, which the
                // coordinator reads as neither committed nor abortable, and
                // resolves when this process exits.
                warn!(
                    error = %format!("{write_err:#}"),
                    "could not record the failed drain signal in the hand-over record"
                );
            }
            return Err(err);
        }
        let recorded = if should_fail_records_after_signal() {
            Err(anyhow::anyhow!(
                "test hook: the hand-over record cannot be written after the drain signal"
            ))
        } else {
            write_handover_record(&self.pid_file, &self.make(HandoverPhase::Committed, None))
        };
        if let Err(write_err) = recorded {
            warn!(
                error = %format!("{write_err:#}"),
                predecessor_pid = self.predecessor_pid,
                "the predecessor was asked to drain but the commit could not be recorded; taking over regardless"
            );
        }
        Ok(())
    }

    fn aborted_by_coordinator(&self) -> bool {
        read_handover_record(&self.pid_file).is_some_and(|record| {
            record.names(self.successor_pid, self.predecessor_pid)
                && record.phase == HandoverPhase::Aborted
        })
    }

    fn make(&self, phase: HandoverPhase, detail: Option<String>) -> HandoverRecord {
        HandoverRecord {
            successor_pid: self.successor_pid,
            predecessor_pid: self.predecessor_pid,
            phase,
            updated_at_ms: now_ms(),
            detail,
        }
    }
}

#[cfg(not(target_os = "macos"))]
/// What the coordinator found when it tried to abort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AbortOutcome {
    /// The abort is recorded; the successor will never signal the predecessor.
    /// `last` is the successor's last record, if it wrote one.
    Aborted { last: Option<HandoverRecord> },
    /// The successor committed first; it must be left to finish.
    AlreadyCommitted(HandoverRecord),
    /// The record reads `signalling`: the successor died while sending the
    /// drain signal, or could not record its outcome. Neither aborted (the
    /// signal may have been delivered, so the successor is not killed) nor
    /// known to be committed.
    InDoubt(HandoverRecord),
}

#[cfg(not(target_os = "macos"))]
/// Coordinator side: atomically abort the hand-over unless `successor_pid` has
/// already committed or its record is in doubt (`signalling`). `on_abort` runs while the lock is still held, so the
/// successor cannot commit between the decision and it (it kills the
/// successor).
pub(crate) fn abort_unless_committed(
    pid_file: &Path,
    successor_pid: u32,
    predecessor_pid: u32,
    on_abort: impl FnOnce(),
) -> Result<AbortOutcome> {
    let _lock = acquire_handover_lock(pid_file)
        .context("taking the hand-over lock to abort the hot upgrade")?;
    let last = read_handover_record(pid_file)
        .filter(|record| record.names(successor_pid, predecessor_pid));
    if let Some(record) = last.as_ref() {
        if record.phase.is_committed() {
            return Ok(AbortOutcome::AlreadyCommitted(record.clone()));
        }
        if record.phase == HandoverPhase::Signalling {
            return Ok(AbortOutcome::InDoubt(record.clone()));
        }
    }
    write_handover_record(
        pid_file,
        &HandoverRecord {
            successor_pid,
            predecessor_pid,
            phase: HandoverPhase::Aborted,
            updated_at_ms: now_ms(),
            detail: Some("activation coordinator gave up before commit".to_string()),
        },
    )
    .context("recording the hand-over abort")?;
    on_abort();
    Ok(AbortOutcome::Aborted { last })
}

#[cfg(not(target_os = "macos"))]
/// Coordinator side: the record of `successor_pid`, if it wrote one.
pub(crate) fn successor_record(
    pid_file: &Path,
    successor_pid: u32,
    predecessor_pid: u32,
) -> Option<HandoverRecord> {
    read_handover_record(pid_file).filter(|record| record.names(successor_pid, predecessor_pid))
}

#[cfg(not(target_os = "macos"))]
/// Render a record for an error message: `phase` plus detail.
pub(crate) fn describe_record(record: Option<&HandoverRecord>) -> String {
    match record {
        None => "no hand-over record (successor predates the protocol or never started)".into(),
        Some(record) => match record.detail.as_deref() {
            Some(detail) => format!("last phase {} ({detail})", record.phase.as_str()),
            None => format!("last phase {}", record.phase.as_str()),
        },
    }
}

/// Parse a duration knob given in whole seconds, falling back to `default`
/// when unset or malformed (a malformed value is logged, never fatal: these
/// knobs tune a hand-over, they must not break one).
pub(crate) fn duration_secs_from_env(name: &str, default: Duration) -> Duration {
    match std::env::var(name) {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(err) => {
                warn!(name, raw, %err, "ignoring malformed duration; using the default");
                default
            }
        },
        Err(_) => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid_file(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("server.pid")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn commit_runs_signal_and_records_committed() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        handover.begin();
        let mut signalled = false;
        handover
            .commit(|| {
                signalled = true;
                Ok(())
            })
            .unwrap();
        assert!(signalled);
        let record = read_handover_record(&pid_file).unwrap();
        assert_eq!(record.phase, HandoverPhase::Committed);
        assert_eq!(record.successor_pid, std::process::id());
        assert_eq!(record.predecessor_pid, 4242);
    }

    /// The shutdown sequence tells a hand-over drain from any other shutdown
    /// by the record: it names this daemon as the predecessor while the
    /// successor is signalling or has committed. No record, another
    /// predecessor, or a hand-over that ended before commit is an ordinary
    /// shutdown, which announces `Goodbye`
    /// (`specs/Auto-Daemonization.md` § Automatic fleet enrollment, step 4).
    #[test]
    #[serial_test::parallel(env)]
    fn a_drain_for_a_hand_over_is_known_by_the_record_naming_this_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let record = |predecessor_pid, phase| HandoverRecord {
            successor_pid: 7,
            predecessor_pid,
            phase,
            updated_at_ms: 0,
            detail: None,
        };
        let mut seen = Vec::new();
        seen.push(("no record", drained_for_handover(&pid_file, 4242)));
        for phase in [
            HandoverPhase::Preparing,
            HandoverPhase::Aborted,
            HandoverPhase::FailedBeforeCommit,
            HandoverPhase::Signalling,
            HandoverPhase::Committed,
            HandoverPhase::Draining,
            HandoverPhase::Starting,
            HandoverPhase::Serving,
            HandoverPhase::FailedAfterCommit,
        ] {
            write_handover_record(&pid_file, &record(4242, phase)).unwrap();
            seen.push((phase.as_str(), drained_for_handover(&pid_file, 4242)));
        }
        write_handover_record(&pid_file, &record(9999, HandoverPhase::Committed)).unwrap();
        seen.push(("another predecessor", drained_for_handover(&pid_file, 4242)));
        assert_eq!(
            seen,
            vec![
                ("no record", false),
                ("preparing", false),
                ("aborted", false),
                ("failed-before-commit", false),
                ("signalling", true),
                ("committed", true),
                ("draining", true),
                ("starting", true),
                ("serving", true),
                ("failed-after-commit", true),
                ("another predecessor", false),
            ]
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn abort_before_commit_prevents_the_signal() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        handover.begin();
        let mut killed = false;
        let outcome =
            abort_unless_committed(&pid_file, std::process::id(), 4242, || killed = true).unwrap();
        assert!(killed);
        assert!(
            matches!(outcome, AbortOutcome::Aborted { last: Some(ref r) } if r.phase == HandoverPhase::Preparing)
        );
        let mut signalled = false;
        let err = handover
            .commit(|| {
                signalled = true;
                Ok(())
            })
            .unwrap_err();
        assert!(
            !signalled,
            "an aborted successor must never signal the predecessor"
        );
        assert!(format!("{err:#}").contains("aborted this hand-over before commit"));
        // A later phase update must not overwrite the abort.
        handover.record(HandoverPhase::Draining, None);
        assert_eq!(
            read_handover_record(&pid_file).unwrap().phase,
            HandoverPhase::Aborted
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn abort_after_commit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        handover.commit(|| Ok(())).unwrap();
        handover.record(HandoverPhase::Draining, Some("waiting".into()));
        let mut killed = false;
        let outcome =
            abort_unless_committed(&pid_file, std::process::id(), 4242, || killed = true).unwrap();
        assert!(!killed, "a committed successor must not be killed");
        assert!(
            matches!(outcome, AbortOutcome::AlreadyCommitted(ref r) if r.phase == HandoverPhase::Draining)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn failed_signal_records_failed_before_commit() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        let err = handover.commit(|| bail!("kill refused")).unwrap_err();
        assert!(format!("{err:#}").contains("kill refused"));
        let record = read_handover_record(&pid_file).unwrap();
        assert_eq!(record.phase, HandoverPhase::FailedBeforeCommit);
        assert!(!record.phase.is_committed());
        let detail = record.detail.unwrap();
        assert!(detail.contains("kill refused") && detail.contains("keeps serving"));
    }

    /// The window between recording and signalling: whoever reads the record
    /// while the signal is being sent — the coordinator polls it without the
    /// lock — must not see `committed`, or it would publish the activation
    /// pointer for a predecessor that the failing signal leaves serving.
    #[test]
    #[serial_test::parallel(env)]
    fn the_record_is_not_committed_until_the_signal_was_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        handover.begin();
        let mut seen = None;
        let _ = handover.commit(|| {
            seen = read_handover_record(&pid_file).map(|r| r.phase);
            bail!("kill refused")
        });
        assert_eq!(seen, Some(HandoverPhase::Signalling));
        assert!(!HandoverPhase::Signalling.is_committed());

        let mut seen = None;
        handover
            .commit(|| {
                seen = read_handover_record(&pid_file).map(|r| r.phase);
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, Some(HandoverPhase::Signalling));
        assert_eq!(
            read_handover_record(&pid_file).unwrap().phase,
            HandoverPhase::Committed
        );
    }

    /// Compatibility across builds: a phase this build does not know (one a
    /// newer successor writes, as `signalling` is to builds before it) reads
    /// as no record, which every decision treats conservatively; and this
    /// build's `signalling` round-trips as written.
    #[test]
    #[serial_test::parallel(env)]
    fn unknown_phase_reads_as_absent_and_signalling_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        fs::write(
            handover_record_path(&pid_file),
            br#"{"successor_pid":2,"predecessor_pid":1,"phase":"some-future-phase","updated_at_ms":0}"#,
        )
        .unwrap();
        assert_eq!(read_handover_record(&pid_file), None);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        write_handover_record(&pid_file, &handover.make(HandoverPhase::Signalling, None)).unwrap();
        let raw = fs::read_to_string(handover_record_path(&pid_file)).unwrap();
        assert!(raw.contains(r#""phase":"signalling""#), "{raw}");
        assert_eq!(
            read_handover_record(&pid_file).map(|r| r.phase),
            Some(HandoverPhase::Signalling)
        );
    }

    #[cfg(not(target_os = "macos"))]
    /// A record left `signalling` (the successor died mid-signal, or could
    /// not record the outcome) is in doubt: the coordinator must not kill the
    /// successor, nor record an abort over it.
    #[test]
    #[serial_test::parallel(env)]
    fn abort_of_a_signalling_successor_is_in_doubt() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let handover = SuccessorHandover::new(&pid_file, 4242);
        write_handover_record(&pid_file, &handover.make(HandoverPhase::Signalling, None)).unwrap();
        let mut killed = false;
        let outcome =
            abort_unless_committed(&pid_file, std::process::id(), 4242, || killed = true).unwrap();
        assert!(
            !killed,
            "a successor that may have signalled must not be killed"
        );
        assert!(
            matches!(outcome, AbortOutcome::InDoubt(ref r) if r.phase == HandoverPhase::Signalling)
        );
        assert_eq!(
            read_handover_record(&pid_file).unwrap().phase,
            HandoverPhase::Signalling
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn records_of_other_successors_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        SuccessorHandover::new(&pid_file, 4242).commit(|| Ok(())).unwrap();
        let other = std::process::id().wrapping_add(1);
        assert!(successor_record(&pid_file, other, 4242).is_none());
        // A stale committed record of another successor does not stop an abort.
        let mut killed = false;
        let outcome = abort_unless_committed(&pid_file, other, 4242, || killed = true).unwrap();
        assert!(killed);
        assert_eq!(outcome, AbortOutcome::Aborted { last: None });
    }

    #[cfg(not(target_os = "macos"))]
    /// A stale record whose successor pid was recycled, but which belongs to a
    /// hand-over from another predecessor, neither blocks a new successor's
    /// commit (as an `aborted` record would) nor makes a coordinator treat it
    /// as committed.
    #[test]
    #[serial_test::parallel(env)]
    fn stale_record_with_a_recycled_successor_pid_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        let me = std::process::id();
        // An earlier attempt from predecessor 1111 left `aborted` for our pid.
        abort_unless_committed(&pid_file, me, 1111, || {}).unwrap();
        let handover = SuccessorHandover::new(&pid_file, 4242);
        assert!(successor_record(&pid_file, me, 4242).is_none());
        handover.commit(|| Ok(())).expect("a stale abort must not block commit");
        // And a stale committed record does not stop the coordinator's abort
        // of a different hand-over.
        let mut killed = false;
        let outcome = abort_unless_committed(&pid_file, me, 5555, || killed = true).unwrap();
        assert!(killed);
        assert_eq!(outcome, AbortOutcome::Aborted { last: None });
    }

    #[test]
    #[serial_test::parallel(env)]
    fn malformed_record_reads_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = pid_file(&dir);
        fs::write(handover_record_path(&pid_file), b"{not json").unwrap();
        assert!(read_handover_record(&pid_file).is_none());
    }
}
