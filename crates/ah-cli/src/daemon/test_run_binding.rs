// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon started under the test harness ends with its test run, and with
//! its test's home (`specs/Auto-Daemonization.md` § "Test-run binding").
//!
//! The daemon an `ah` command auto-starts is detached (`setsid()`, no idle
//! timeout, `crates/ah-server/src/spawn.rs`), so neither the test that caused
//! it nor the runner that ran that test can end it by ending themselves. Every
//! harness that stopped such a daemon did it from the outside: a `Drop`, a
//! watchdog script (`crates/ah-cli/tests/common/private_daemon.rs`), the
//! suite's cleanup script. Each covered some tests and none covered a test run
//! that was itself killed. On 2026-11-05 a shared host had 133 debug daemons
//! left by such runs, each polling the host's ZFS, and 601 `zfs` processes in
//! uninterruptible sleep; the OOM killer took the user's session.
//!
//! So the binding lives in the daemon. Two rules:
//!
//! - **Owner.** `scripts/run-test-suite.sh` exports its own identity,
//!   `AH_TEST_SUITE_OWNER_PID` and `AH_TEST_SUITE_OWNER_START_TIME` (on Linux
//!   the kernel start time in clock ticks, field 22 of `/proc/<pid>/stat`;
//!   elsewhere `ps -o lstart`). Every test process inherits them, and the
//!   auto-daemonization spawner passes them on. A daemon that has both watches
//!   that process; once it is gone, or a process with another start time holds
//!   its pid, the daemon shuts down. This holds when the suite is `SIGKILL`ed:
//!   nothing in the suite has to run. Off Linux the start time cannot be read
//!   exactly, so only the pid's existence is checked (a reused pid keeps the
//!   daemon alive; it never ends a daemon wrongly).
//! - **Home.** Under the test harness only
//!   ([`ah_domain_types::test_harness::under_test_harness`]), the daemon also
//!   watches its `AH_HOME` and the directory holding its PID file. A test that
//!   ends normally drops its `TempDir`, and its daemon goes with it, while the
//!   suite runs on. A directory is watched only once it has been seen to
//!   exist, so a daemon that creates its home is not mistaken for one whose
//!   home went away.
//!
//! The shutdown is the ordinary graceful one: [`TestRunWatch`] notifies the
//! daemon's shutdown arm, which runs the bounded sequence of
//! `daemon::shutdown`. A daemon still not shut down [`HARD_EXIT_AFTER`] later
//! (one stuck in its startup, before it awaits that arm) is ended with
//! `_exit`. Without the variables and outside the harness nothing is watched:
//! a production daemon's lifetime is unchanged.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tracing::{info, warn};

/// The test-suite wrapper's pid (`scripts/run-test-suite.sh`).
pub const OWNER_PID_ENV: &str = "AH_TEST_SUITE_OWNER_PID";
/// The test-suite wrapper's start time (`scripts/run-test-suite.sh`).
pub const OWNER_START_TIME_ENV: &str = "AH_TEST_SUITE_OWNER_START_TIME";

/// How often the owner and the watched directories are checked.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long after the release a daemon that has not exited is ended with
/// `_exit`: longer than the graceful shutdown's own deadline
/// (`daemon::shutdown::DEFAULT_SHUTDOWN_DEADLINE`, 15 s), so it only fires for
/// a daemon that never reached its shutdown.
pub const HARD_EXIT_AFTER: Duration = Duration::from_secs(30);

/// The test-suite process a daemon belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub pid: u32,
    /// The start time the suite recorded for itself; compared as a string.
    pub start_time: String,
}

/// What a daemon is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestRunBinding {
    pub owner: Option<Owner>,
    /// Directories whose removal ends the daemon (test harness only).
    pub homes: Vec<PathBuf>,
}

/// Why a bound daemon is shutting down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// The owner process is gone (or its pid now names another process).
    OwnerGone,
    /// A watched directory was removed.
    HomeRemoved,
}

impl Release {
    /// The reason the shutdown log names.
    pub fn reason(self) -> &'static str {
        match self {
            Self::OwnerGone => "test-run owner gone",
            Self::HomeRemoved => "test home removed",
        }
    }
}

/// What a probe of the owner found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerState {
    /// The pid runs, and (where it can be read) with the recorded start time.
    Alive,
    /// No such process, a zombie, or another start time.
    Gone,
}

impl TestRunBinding {
    /// The binding of a daemon whose PID file is `pid_file`, from an injected
    /// environment. `None` when there is nothing to watch.
    pub fn from_env_with(pid_file: &Path, env: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let owner = parse_owner(
            env(OWNER_PID_ENV).as_deref(),
            env(OWNER_START_TIME_ENV).as_deref(),
            cfg!(target_os = "linux"),
        );
        let mut homes = Vec::new();
        if ah_domain_types::test_harness::under_test_harness_with(&env) {
            if let Some(home) = env("AH_HOME").filter(|home| !home.is_empty()) {
                homes.push(PathBuf::from(home));
            }
            if let Some(parent) = pid_file.parent().filter(|parent| !parent.as_os_str().is_empty())
            {
                if !homes.iter().any(|home| home == parent) {
                    homes.push(parent.to_path_buf());
                }
            }
        }
        (owner.is_some() || !homes.is_empty()).then_some(Self { owner, homes })
    }

    /// [`Self::from_env_with`] read from the process environment.
    pub fn from_process_env(pid_file: &Path) -> Option<Self> {
        Self::from_env_with(pid_file, |name| std::env::var_os(name))
    }

    /// Start watching on a thread of its own. The returned handle notifies the
    /// daemon's shutdown arm on release; dropping it stops the watch.
    pub fn watch(self) -> TestRunWatch {
        let shared = Arc::new(Shared::default());
        let thread_shared = Arc::clone(&shared);
        info!(
            owner = ?self.owner,
            homes = ?self.homes,
            "test-run binding: this daemon ends with its test-suite run or its test home"
        );
        let spawned = std::thread::Builder::new()
            .name("ah-test-run-binding".into())
            .spawn(move || watch_loop(self, &thread_shared));
        if let Err(error) = spawned {
            warn!(%error, "test-run binding: could not start the watch thread");
        }
        TestRunWatch { shared }
    }
}

/// The owner named by the two variables, when both are present and well
/// formed. `linux`: the start time must be a tick count.
pub fn parse_owner(
    pid: Option<&std::ffi::OsStr>,
    start_time: Option<&std::ffi::OsStr>,
    linux: bool,
) -> Option<Owner> {
    let pid = pid?.to_str()?.trim().parse::<u32>().ok()?;
    let start_time = start_time?.to_str()?.trim().to_string();
    // pid 1 is never a test suite, and a pid past `i32::MAX` cannot be
    // signalled.
    if pid <= 1 || i32::try_from(pid).is_err() || start_time.is_empty() {
        return None;
    }
    if linux && !start_time.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(Owner { pid, start_time })
}

/// The start time (field 22) and whether the process is a zombie, from the
/// text of a `/proc/<pid>/stat`. The command name (field 2) is parenthesized
/// and may itself contain spaces and parentheses, so fields are counted from
/// the last `)` (<https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>).
pub fn parse_proc_stat(stat: &str) -> Option<(String, bool)> {
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // fields[0] is field 3 (state); field 22 is fields[19].
    let state = *fields.first()?;
    let start = fields.get(19)?;
    Some(((*start).to_string(), state == "Z"))
}

/// Whether `owner` still runs: with the recorded start time where `/proc`
/// gives it, else by `kill(pid, 0)`.
pub fn probe_owner(owner: &Owner) -> OwnerState {
    match std::fs::read_to_string(format!("/proc/{}/stat", owner.pid)) {
        Ok(stat) => match parse_proc_stat(&stat) {
            Some((start, zombie)) if !zombie && start == owner.start_time => OwnerState::Alive,
            Some(_) => OwnerState::Gone,
            // Unparseable: never end a daemon on a misread.
            None => OwnerState::Alive,
        },
        Err(error) if Path::new("/proc/self/stat").exists() => {
            // Only "no such process" ends the daemon: `ENOENT` for a pid with
            // no `/proc` entry, `ESRCH` for one that exited during the read.
            // Anything else (`EMFILE` on a loaded daemon, `EACCES`) is a
            // failure to look, and the next poll looks again.
            if error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(ESRCH) {
                OwnerState::Gone
            } else {
                OwnerState::Alive
            }
        }
        Err(_) => probe_owner_without_procfs(owner.pid),
    }
}

/// `ESRCH`, the error a read of an exited process's `/proc` entry returns.
/// Only consulted where `/proc` exists.
#[cfg(unix)]
const ESRCH: i32 = libc::ESRCH;
#[cfg(not(unix))]
const ESRCH: i32 = -1;

#[cfg(unix)]
fn probe_owner_without_procfs(pid: u32) -> OwnerState {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return OwnerState::Gone;
    };
    // SAFETY: signal 0 only checks that the pid exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if alive {
        OwnerState::Alive
    } else {
        OwnerState::Gone
    }
}

#[cfg(not(unix))]
fn probe_owner_without_procfs(_pid: u32) -> OwnerState {
    // No portable check: never end a daemon on a guess.
    OwnerState::Alive
}

/// Whether `path` is known to be gone. Any error other than "not found"
/// (a permission problem, a hung mount) leaves the daemon alone.
fn removed(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// The decision of one poll. `seen[i]` records that `binding.homes[i]` has
/// existed; it is updated here. Pure apart from the injected probes.
pub fn poll_once(
    binding: &TestRunBinding,
    seen: &mut [bool],
    owner_state: impl Fn(&Owner) -> OwnerState,
    is_removed: impl Fn(&Path) -> bool,
) -> Option<Release> {
    if let Some(owner) = &binding.owner {
        if owner_state(owner) == OwnerState::Gone {
            return Some(Release::OwnerGone);
        }
    }
    for (home, seen) in binding.homes.iter().zip(seen.iter_mut()) {
        if is_removed(home) {
            if *seen {
                return Some(Release::HomeRemoved);
            }
        } else {
            *seen = true;
        }
    }
    None
}

#[derive(Default)]
struct Shared {
    /// Set when the handle is dropped: the daemon's run is over.
    stopped: AtomicBool,
    release: OnceLock<Release>,
    notify: tokio::sync::Notify,
}

fn watch_loop(binding: TestRunBinding, shared: &Shared) {
    let mut seen = vec![false; binding.homes.len()];
    let release = loop {
        if shared.stopped.load(Ordering::Acquire) {
            return;
        }
        if let Some(release) = poll_once(&binding, &mut seen, probe_owner, removed) {
            break release;
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    if shared.stopped.load(Ordering::Acquire) {
        return;
    }
    warn!(
        reason = release.reason(),
        owner = ?binding.owner,
        homes = ?binding.homes,
        "test-run binding released: shutting this daemon down"
    );
    // The daemon's stderr is its log file; this line reaches it even if the
    // tracing appender does not drain in time.
    to_stderr(format_args!(
        "ah daemon: {} ({:?}, {:?}); shutting down",
        release.reason(),
        binding.owner,
        binding.homes
    ));
    let _ = shared.release.set(release);
    // `notify_one` stores a permit when no task waits yet, so a daemon still
    // in its startup sees the release as soon as it awaits its shutdown arm.
    shared.notify.notify_one();

    let deadline = Instant::now() + HARD_EXIT_AFTER;
    while Instant::now() < deadline {
        if shared.stopped.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if shared.stopped.load(Ordering::Acquire) {
        return;
    }
    to_stderr(format_args!(
        "ah daemon: {} and the daemon did not shut down within {HARD_EXIT_AFTER:?}; exiting",
        release.reason()
    ));
    super::shutdown::exit_now(1);
}

/// One line straight to stderr, which is the daemon's log file: the tracing
/// appender is non-blocking and `_exit` does not flush it.
fn to_stderr(line: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

/// A running watch. Await [`Self::released`] in the daemon's shutdown arm;
/// drop it when the daemon's run is over.
pub struct TestRunWatch {
    shared: Arc<Shared>,
}

impl TestRunWatch {
    /// A handle on the release, for the shutdown arm.
    pub fn release(&self) -> TestRunRelease {
        TestRunRelease {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for TestRunWatch {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
    }
}

/// Resolves once the binding is released.
#[derive(Clone)]
pub struct TestRunRelease {
    shared: Arc<Shared>,
}

impl TestRunRelease {
    /// Wait for the release and return its reason.
    pub async fn released(&self) -> &'static str {
        loop {
            if let Some(release) = self.shared.release.get() {
                return release.reason();
            }
            self.shared.notify.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> =
            pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |name| map.get(name).cloned()
    }

    const PID_FILE: &str = "/t/ah-home/server.pid";

    /// Production: no suite identity, no harness marker, nothing watched.
    #[test]
    fn a_production_daemon_is_not_bound() {
        assert_eq!(
            TestRunBinding::from_env_with(Path::new(PID_FILE), env(&[("AH_HOME", "/t/ah-home")])),
            None
        );
    }

    #[test]
    fn the_owner_is_read_from_the_suite_identity() {
        let binding = TestRunBinding::from_env_with(
            Path::new(PID_FILE),
            env(&[(OWNER_PID_ENV, "4242"), (OWNER_START_TIME_ENV, "987654")]),
        )
        .expect("bound");
        assert_eq!(
            binding.owner,
            Some(Owner {
                pid: 4242,
                start_time: "987654".into()
            })
        );
        assert!(
            binding.homes.is_empty(),
            "no harness marker: no home binding"
        );
    }

    #[test]
    fn a_malformed_or_partial_identity_binds_no_owner() {
        let none = |pid: Option<&str>, start: Option<&str>, linux: bool| {
            parse_owner(
                pid.map(std::ffi::OsStr::new),
                start.map(std::ffi::OsStr::new),
                linux,
            )
        };
        assert_eq!(none(Some("4242"), None, true), None);
        assert_eq!(none(None, Some("1"), true), None);
        assert_eq!(none(Some("1"), Some("5"), true), None, "pid 1");
        assert_eq!(none(Some("0"), Some("5"), true), None);
        assert_eq!(none(Some("x"), Some("5"), true), None);
        assert_eq!(none(Some("4294967295"), Some("5"), true), None);
        assert_eq!(none(Some("4242"), Some(""), true), None);
        assert_eq!(
            none(Some("4242"), Some("Thu Nov  5 04:00:15 2026"), true),
            None,
            "Linux records ticks"
        );
        assert!(none(Some("4242"), Some("Thu Nov  5 04:00:15 2026"), false).is_some());
    }

    #[test]
    fn under_the_harness_the_home_and_the_pid_file_directory_are_watched() {
        let binding = TestRunBinding::from_env_with(
            Path::new("/t/run/server.pid"),
            env(&[("NEXTEST", "1"), ("AH_HOME", "/t/ah-home")]),
        )
        .expect("bound");
        assert_eq!(binding.owner, None);
        assert_eq!(
            binding.homes,
            vec![PathBuf::from("/t/ah-home"), PathBuf::from("/t/run")]
        );
        let same = TestRunBinding::from_env_with(
            Path::new(PID_FILE),
            env(&[("AH_TEST_HARNESS", "1"), ("AH_HOME", "/t/ah-home")]),
        )
        .expect("bound");
        assert_eq!(same.homes, vec![PathBuf::from("/t/ah-home")], "listed once");
    }

    #[test]
    fn the_stat_start_time_is_counted_from_the_last_parenthesis() {
        // A command name with spaces and a `)` of its own.
        let mut stat = String::from("123 (a) b (c) S 1 123 123 0 -1 4194560");
        for field in 10..=21 {
            stat.push_str(&format!(" {field}"));
        }
        stat.push_str(" 55555 0 0");
        assert_eq!(parse_proc_stat(&stat), Some(("55555".into(), false)));
        let zombie = stat.replacen(") S ", ") Z ", 1);
        assert_eq!(parse_proc_stat(&zombie), Some(("55555".into(), true)));
        assert_eq!(parse_proc_stat("garbage"), None);
    }

    #[test]
    fn this_process_is_its_own_live_owner_and_a_different_start_is_not() {
        let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
            return; // no procfs
        };
        let (start, _) = parse_proc_stat(&stat).expect("own stat");
        let me = Owner {
            pid: std::process::id(),
            start_time: start.clone(),
        };
        assert_eq!(probe_owner(&me), OwnerState::Alive);
        let reused = Owner {
            start_time: format!("{start}1"),
            ..me
        };
        assert_eq!(probe_owner(&reused), OwnerState::Gone, "a reused pid");
        // Past any `pid_max` (at most 2^22): no such process.
        let absent = Owner {
            pid: 1 << 30,
            start_time: start,
        };
        assert_eq!(probe_owner(&absent), OwnerState::Gone, "no such process");
    }

    #[test]
    fn a_gone_owner_releases_and_a_live_one_does_not() {
        let binding = TestRunBinding {
            owner: Some(Owner {
                pid: 4242,
                start_time: "1".into(),
            }),
            homes: Vec::new(),
        };
        assert_eq!(
            poll_once(&binding, &mut [], |_| OwnerState::Alive, |_| false),
            None
        );
        assert_eq!(
            poll_once(&binding, &mut [], |_| OwnerState::Gone, |_| false),
            Some(Release::OwnerGone)
        );
    }

    /// A home that does not exist yet is not a removed home: it is watched
    /// from the first poll that finds it.
    #[test]
    fn a_home_releases_only_once_it_was_seen_and_then_removed() {
        let binding = TestRunBinding {
            owner: None,
            homes: vec![PathBuf::from("/t/ah-home")],
        };
        let mut seen = vec![false];
        let exists = Cell::new(false);
        let probe = |_: &Path| !exists.get();
        assert_eq!(
            poll_once(&binding, &mut seen, |_| OwnerState::Alive, probe),
            None,
            "not created yet"
        );
        exists.set(true);
        assert_eq!(
            poll_once(&binding, &mut seen, |_| OwnerState::Alive, probe),
            None
        );
        exists.set(false);
        assert_eq!(
            poll_once(&binding, &mut seen, |_| OwnerState::Alive, probe),
            Some(Release::HomeRemoved)
        );
    }

    #[test]
    fn removal_is_only_a_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!removed(dir.path()));
        assert!(removed(&dir.path().join("absent")));
    }

    /// The release reaches a shutdown arm that awaits it only later, as a
    /// daemon still in its startup does.
    #[tokio::test]
    async fn a_release_before_anyone_awaits_it_is_not_lost() {
        let watch = TestRunWatch {
            shared: Arc::new(Shared::default()),
        };
        let release = watch.release();
        let _ = watch.shared.release.set(Release::HomeRemoved);
        watch.shared.notify.notify_one();
        let reason = tokio::time::timeout(Duration::from_secs(5), release.released())
            .await
            .expect("the stored release is seen");
        assert_eq!(reason, "test home removed");
    }
}
