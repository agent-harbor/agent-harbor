// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Retention of the guard's generated redirect logs.
//!
//! A generated redirect log is named `output-guard-<pid>-<millis>.log`, where
//! `<pid>` is the process that wrote it (its *writer*), and a capped log keeps
//! its previous part beside it as `<name>.1` ([`crate::FileRedirect`]). Four
//! rules keep these logs from filling the disk, even a shared tmpfs `/tmp`
//! (`specs/Agent-Anti-Halting.md` § "Output Guard" → "Redirect log retention"):
//!
//! - each log is capped in size ([`crate::FileRedirect::create_capped`]);
//! - a writer's logs together stay within a budget: starting a log removes the
//!   writer's own oldest finished logs until they fit ([`trim_own_logs`]);
//! - a writer that exits normally removes the logs it generated
//!   ([`remove_at_exit`]);
//! - a writer that died cannot, so the next guard that starts a log sweeps the
//!   directory ([`sweep_dead_writer_logs`]). Of each dead writer's logs it keeps
//!   only the newest, for diagnosing the death, and removes that one too once
//!   it is [`DEAD_WRITER_RETENTION`] old.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, Once, PoisonError, TryLockError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a dead writer's newest log is kept for diagnosis.
pub const DEAD_WRITER_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

const LOG_PREFIX: &str = "output-guard-";
const LOG_SUFFIX: &str = ".log";
const ROTATED_SUFFIX: &str = ".1";

/// The file name of a generated log written by `pid` at `millis` since the
/// Unix epoch.
pub(crate) fn log_name(pid: u32, millis: u128) -> String {
    format!("{LOG_PREFIX}{pid}-{millis}{LOG_SUFFIX}")
}

/// Where a capped log keeps its previous part: the log's path with `.1`
/// appended.
#[must_use]
pub fn rotated_path(path: &Path) -> PathBuf {
    let mut rotated = OsString::from(path.as_os_str());
    rotated.push(ROTATED_SUFFIX);
    PathBuf::from(rotated)
}

/// Parses a generated log's file name, or its rotated part's, into the
/// writer's pid and the log's creation time in milliseconds.
fn parse_log_name(name: &str) -> Option<(u32, u128)> {
    let log = name.strip_suffix(ROTATED_SUFFIX).unwrap_or(name);
    let stem = log.strip_prefix(LOG_PREFIX)?.strip_suffix(LOG_SUFFIX)?;
    let (pid, millis) = stem.split_once('-')?;
    Some((pid.parse().ok()?, millis.parse().ok()?))
}

/// What one sweep did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepReport {
    /// Logs removed (each with its rotated part, if it had one).
    pub removed: Vec<PathBuf>,
    /// Dead writers' newest logs, kept for diagnosis until they are
    /// [`DEAD_WRITER_RETENTION`] old.
    pub kept_for_diagnosis: Vec<PathBuf>,
}

/// Removes the generated logs in `dir` whose writer is gone, keeping each dead
/// writer's newest log until it is [`DEAD_WRITER_RETENTION`] old.
///
/// Logs of this process and of live processes are never touched: their writer
/// may still point its agent at them. A writer counts as live when the process
/// exists, including another user's process (on Unix, `kill(pid, 0)` answers
/// `EPERM`). Platforms without that check treat every writer as live, so the
/// sweep removes nothing there. Every I/O error is skipped: the sweep runs on
/// the guard's live path and must not fail it.
///
/// A dead writer whose pid has since been reused looks live and its logs stay
/// until that process ends too.
pub fn sweep_dead_writer_logs(dir: &Path, now: SystemTime) -> SweepReport {
    sweep_with(dir, now, std::process::id(), writer_is_alive)
}

fn sweep_with(
    dir: &Path,
    now: SystemTime,
    own_pid: u32,
    is_alive: impl Fn(u32) -> bool,
) -> SweepReport {
    let mut report = SweepReport::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return report;
    };

    let mut alive: HashMap<u32, bool> = HashMap::new();
    let mut dead_writers: HashMap<u32, Vec<(u128, PathBuf)>> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((pid, millis)) = parse_log_name(name) else {
            continue;
        };
        if pid == own_pid || *alive.entry(pid).or_insert_with(|| is_alive(pid)) {
            continue;
        }
        let log = dir.join(name.strip_suffix(ROTATED_SUFFIX).unwrap_or(name));
        let logs = dead_writers.entry(pid).or_default();
        if !logs.iter().any(|(_, known)| *known == log) {
            logs.push((millis, log));
        }
    }

    for mut logs in dead_writers.into_values() {
        logs.sort();
        let newest = logs.pop();
        for (_, log) in logs {
            if remove_log(&log) {
                report.removed.push(log);
            }
        }
        if let Some((millis, log)) = newest {
            let written =
                last_written(&log).unwrap_or_else(|| UNIX_EPOCH + duration_from_millis(millis));
            let expired = now.duration_since(written).is_ok_and(|age| age >= DEAD_WRITER_RETENTION);
            if expired {
                if remove_log(&log) {
                    report.removed.push(log);
                }
            } else {
                report.kept_for_diagnosis.push(log);
            }
        }
    }
    report
}

fn duration_from_millis(millis: u128) -> Duration {
    Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
}

/// When the log or its rotated part was last written, whichever is later.
fn last_written(log: &Path) -> Option<SystemTime> {
    [log.to_path_buf(), rotated_path(log)]
        .iter()
        .filter_map(|path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok())
        .max()
}

/// Removes a log and its rotated part; true if either went.
fn remove_log(log: &Path) -> bool {
    let removed_log = std::fs::remove_file(log).is_ok();
    let removed_rotated = std::fs::remove_file(rotated_path(log)).is_ok();
    removed_log || removed_rotated
}

/// Locks a retention registry, recovering it if a thread panicked while
/// holding it: the registries hold plain paths, which a panic cannot leave
/// half-written.
fn lock<T>(registry: &Mutex<T>) -> MutexGuard<'_, T> {
    registry.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Logs this process is still writing, which [`trim_own_logs`] never removes.
static ACTIVE_LOGS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Marks a log as still being written by this process for as long as it
/// lives. [`crate::FileRedirect`] holds one, so a command's log is protected
/// from its own process's budget until the command's guard finishes.
#[derive(Debug)]
pub(crate) struct ActiveLog(PathBuf);

impl ActiveLog {
    pub(crate) fn new(log: PathBuf) -> Self {
        lock(&ACTIVE_LOGS).push(log.clone());
        Self(log)
    }
}

impl Drop for ActiveLog {
    fn drop(&mut self) {
        let mut active = lock(&ACTIVE_LOGS);
        if let Some(at) = active.iter().position(|log| *log == self.0) {
            active.swap_remove(at);
        }
    }
}

/// Removes this process's own oldest finished logs in `dir` until its logs,
/// plus an `incoming` log of that many bytes, fit within `budget` bytes.
/// Returns the logs removed.
///
/// A per-log cap alone does not bound a long-lived writer: one session on a
/// 32 GB tmpfs `/tmp` held 52 logs (2.5 GB) of its own. Only logs this process
/// wrote are counted or removed, never one a guard of it is still writing
/// ([`ActiveLog`]) and never another process's. Sizes include each log's
/// rotated part. I/O errors are skipped, as in the sweep.
pub fn trim_own_logs(dir: &Path, budget: u64, incoming: u64) -> Vec<PathBuf> {
    let active = lock(&ACTIVE_LOGS).clone();
    trim_with(dir, std::process::id(), budget, incoming, &active)
}

fn trim_with(
    dir: &Path,
    own_pid: u32,
    budget: u64,
    incoming: u64,
    active: &[PathBuf],
) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    // Each own log, with its creation time and its bytes on disk.
    let mut own_logs: HashMap<PathBuf, (u128, u64)> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((pid, millis)) = parse_log_name(name) else {
            continue;
        };
        if pid != own_pid {
            continue;
        }
        let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        let log = dir.join(name.strip_suffix(ROTATED_SUFFIX).unwrap_or(name));
        let (_, total) = own_logs.entry(log).or_insert((millis, 0));
        *total = total.saturating_add(bytes);
    }

    let mut total = own_logs.values().fold(0u64, |sum, (_, bytes)| sum.saturating_add(*bytes));
    let mut oldest_first: Vec<(u128, u64, PathBuf)> = own_logs
        .into_iter()
        .filter(|(log, _)| !active.contains(log))
        .map(|(log, (millis, bytes))| (millis, bytes, log))
        .collect();
    oldest_first.sort();

    let mut removed = Vec::new();
    for (_, bytes, log) in oldest_first {
        if total.saturating_add(incoming) <= budget {
            break;
        }
        if remove_log(&log) {
            total = total.saturating_sub(bytes);
            removed.push(log);
        }
    }
    removed
}

#[cfg(unix)]
fn writer_is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        // No process has a pid outside `pid_t`.
        return false;
    };
    if pid <= 0 {
        // `kill` would address a process group; keep the log.
        return true;
    }
    // SAFETY: signal 0 delivers nothing; `kill` only checks that the process
    // exists and that we may signal it.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn writer_is_alive(_pid: u32) -> bool {
    true
}

/// Generated logs this process removes when it exits normally.
static EXIT_REMOVALS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static EXIT_HOOK: Once = Once::new();

/// Removes `log` (and its rotated part) when this process exits normally:
/// returns from `main` or calls `exit`.
///
/// A process that aborts or is killed by a signal runs no exit handlers, so
/// its logs stay for diagnosis until [`sweep_dead_writer_logs`] ages them out.
/// On platforms without `atexit` the logs are left to that sweep.
pub fn remove_at_exit(log: PathBuf) {
    lock(&EXIT_REMOVALS).push(log);
    EXIT_HOOK.call_once(register_exit_hook);
}

fn remove_registered_logs() {
    // `try_lock`: a thread still holding the lock while the process exits
    // must not hang the exit. Those logs are left to the sweep.
    let logs = match EXIT_REMOVALS.try_lock() {
        Ok(logs) => logs,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    for log in logs.iter() {
        let _ = std::fs::remove_file(log);
        let _ = std::fs::remove_file(rotated_path(log));
    }
}

#[cfg(unix)]
fn register_exit_hook() {
    extern "C" fn on_exit() {
        remove_registered_logs();
    }
    // SAFETY: `on_exit` is a plain function that neither unwinds nor depends
    // on state torn down before exit handlers run. A failed registration only
    // leaves the logs to the sweep.
    let _ = unsafe { libc::atexit(on_exit) };
}

#[cfg(not(unix))]
fn register_exit_hook() {
    let _ = remove_registered_logs;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File, FileTimes};
    use tempfile::TempDir;

    const OWN_PID: u32 = 100;
    const LIVE_PID: u32 = 200;
    const DEAD_PID: u32 = 300;
    const OTHER_DEAD_PID: u32 = 400;

    fn is_alive(pid: u32) -> bool {
        pid == OWN_PID || pid == LIVE_PID
    }

    fn hours(n: u64) -> Duration {
        Duration::from_secs(n * 60 * 60)
    }

    /// Writes a log last modified `age` before `now`.
    fn write_log(dir: &Path, pid: u32, millis: u128, age: Duration, now: SystemTime) -> PathBuf {
        let path = dir.join(log_name(pid, millis));
        write_aged(&path, age, now);
        path
    }

    fn write_aged(path: &Path, age: Duration, now: SystemTime) {
        fs::write(path, b"output\n").unwrap();
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(now - age)).unwrap();
    }

    #[test]
    fn names_round_trip_and_rotated_parts_name_their_log() {
        assert_eq!(
            parse_log_name(&log_name(4242, 1_764_000_000_123)),
            Some((4242, 1_764_000_000_123))
        );
        let rotated = rotated_path(Path::new("/x/output-guard-7-9.log"));
        assert_eq!(rotated, Path::new("/x/output-guard-7-9.log.1"));
        assert_eq!(parse_log_name("output-guard-7-9.log.1"), Some((7, 9)));
        for foreign in [
            "output-guard-7.log",
            "output-guard-x-9.log",
            "build.log",
            "output-guard-7-9.txt",
        ] {
            assert_eq!(parse_log_name(foreign), None, "{foreign}");
        }
    }

    #[test]
    fn a_dead_writers_day_old_last_log_is_removed_with_its_rotated_part() {
        let dir = TempDir::new().unwrap();
        let now = SystemTime::now();
        let log = write_log(dir.path(), DEAD_PID, 1, hours(25), now);
        write_aged(&rotated_path(&log), hours(25), now);

        let report = sweep_with(dir.path(), now, OWN_PID, is_alive);

        assert_eq!(report.removed, vec![log.clone()]);
        assert!(!log.exists());
        assert!(!rotated_path(&log).exists());
    }

    #[test]
    fn a_dead_writers_last_log_is_kept_for_a_day_and_its_older_logs_go_now() {
        let dir = TempDir::new().unwrap();
        let now = SystemTime::now();
        let older = write_log(dir.path(), DEAD_PID, 1, hours(2), now);
        let last = write_log(dir.path(), DEAD_PID, 2, hours(1), now);

        let report = sweep_with(dir.path(), now, OWN_PID, is_alive);

        assert_eq!(report.removed, vec![older.clone()]);
        assert_eq!(report.kept_for_diagnosis, vec![last.clone()]);
        assert!(!older.exists());
        assert!(last.exists());
    }

    #[test]
    fn the_last_log_is_judged_by_its_newest_part() {
        let dir = TempDir::new().unwrap();
        let now = SystemTime::now();
        let log = write_log(dir.path(), DEAD_PID, 1, hours(30), now);
        write_aged(&rotated_path(&log), hours(30), now);
        // The writer rotated, then kept writing the log until an hour ago.
        write_aged(&log, hours(1), now);

        let report = sweep_with(dir.path(), now, OWN_PID, is_alive);

        assert_eq!(report.kept_for_diagnosis, vec![log.clone()]);
        assert!(log.exists() && rotated_path(&log).exists());
    }

    #[test]
    fn logs_of_live_writers_and_of_this_process_are_never_removed() {
        let dir = TempDir::new().unwrap();
        let now = SystemTime::now();
        let own = write_log(dir.path(), OWN_PID, 1, hours(24 * 30), now);
        let own_older = write_log(dir.path(), OWN_PID, 0, hours(24 * 31), now);
        let live = write_log(dir.path(), LIVE_PID, 1, hours(24 * 30), now);
        let live_older = write_log(dir.path(), LIVE_PID, 0, hours(24 * 31), now);
        let unrelated = dir.path().join("build.log");
        write_aged(&unrelated, hours(24 * 30), now);

        let report = sweep_with(dir.path(), now, OWN_PID, |pid| pid == LIVE_PID);

        assert_eq!(report, SweepReport::default());
        for path in [own, own_older, live, live_older, unrelated] {
            assert!(path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn each_dead_writer_keeps_its_own_last_log() {
        let dir = TempDir::new().unwrap();
        let now = SystemTime::now();
        let first = write_log(dir.path(), DEAD_PID, 5, hours(1), now);
        let second = write_log(dir.path(), OTHER_DEAD_PID, 1, hours(1), now);

        let mut report = sweep_with(dir.path(), now, OWN_PID, is_alive);
        report.kept_for_diagnosis.sort();

        assert!(report.removed.is_empty());
        assert_eq!(report.kept_for_diagnosis, vec![first, second]);
    }

    #[test]
    fn a_missing_directory_sweeps_nothing() {
        let dir = TempDir::new().unwrap();
        let report = sweep_with(
            &dir.path().join("absent"),
            SystemTime::now(),
            OWN_PID,
            is_alive,
        );
        assert_eq!(report, SweepReport::default());
    }

    /// Writes an own log of `bytes` bytes created at `millis`.
    fn sized_log(dir: &Path, pid: u32, millis: u128, bytes: usize) -> PathBuf {
        let path = dir.join(log_name(pid, millis));
        fs::write(&path, vec![b'x'; bytes]).unwrap();
        path
    }

    const KIB: usize = 1024;

    #[test]
    fn a_writer_over_its_budget_loses_its_oldest_logs_first() {
        let dir = TempDir::new().unwrap();
        let logs: Vec<PathBuf> = (1..=6)
            .map(|millis| sized_log(dir.path(), OWN_PID, millis, 100 * KIB))
            .collect();

        // 600 KiB on disk; a 64 KiB log is coming; the budget is 300 KiB.
        let removed = trim_with(dir.path(), OWN_PID, 300 * KIB as u64, 64 * KIB as u64, &[]);

        assert_eq!(removed, logs[..4].to_vec());
        assert!(logs[..4].iter().all(|log| !log.exists()));
        assert!(logs[4..].iter().all(|log| log.exists()));
    }

    #[test]
    fn a_rotated_part_counts_toward_its_logs_size_and_goes_with_it() {
        let dir = TempDir::new().unwrap();
        let old = sized_log(dir.path(), OWN_PID, 1, 50 * KIB);
        fs::write(rotated_path(&old), vec![b'x'; 50 * KIB]).unwrap();
        let new = sized_log(dir.path(), OWN_PID, 2, 50 * KIB);

        // 150 KiB in all: removing the old log frees 100 KiB, its part included.
        let removed = trim_with(dir.path(), OWN_PID, 100 * KIB as u64, 0, &[]);

        assert_eq!(removed, vec![old.clone()]);
        assert!(!old.exists() && !rotated_path(&old).exists());
        assert!(new.exists());
    }

    #[test]
    fn a_writer_within_its_budget_keeps_every_log() {
        let dir = TempDir::new().unwrap();
        let logs: Vec<PathBuf> =
            (1..=3).map(|millis| sized_log(dir.path(), OWN_PID, millis, 10 * KIB)).collect();

        assert!(trim_with(dir.path(), OWN_PID, 100 * KIB as u64, 64 * KIB as u64, &[]).is_empty());
        assert!(logs.iter().all(|log| log.exists()));
    }

    #[test]
    fn the_budget_never_removes_a_log_still_being_written_or_another_writers() {
        let dir = TempDir::new().unwrap();
        let still_written = sized_log(dir.path(), OWN_PID, 1, 100 * KIB);
        let finished = sized_log(dir.path(), OWN_PID, 2, 100 * KIB);
        let others = sized_log(dir.path(), LIVE_PID, 0, 500 * KIB);

        let removed = trim_with(
            dir.path(),
            OWN_PID,
            0,
            0,
            std::slice::from_ref(&still_written),
        );

        assert_eq!(removed, vec![finished.clone()]);
        assert!(still_written.exists() && others.exists());
    }

    #[test]
    fn a_log_is_active_until_its_marker_is_dropped() {
        let log = PathBuf::from("/nonexistent/output-guard-1-1.log");
        let marker = ActiveLog::new(log.clone());
        assert!(lock(&ACTIVE_LOGS).contains(&log));
        drop(marker);
        assert!(!lock(&ACTIVE_LOGS).contains(&log));
    }

    #[cfg(unix)]
    #[test]
    fn liveness_sees_this_process_and_not_a_reaped_child() {
        assert!(writer_is_alive(std::process::id()));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!writer_is_alive(pid));
        assert!(!writer_is_alive(u32::MAX));
    }
}
