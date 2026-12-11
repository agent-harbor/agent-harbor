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
//!   elsewhere the [`UTC_LSTART_SUFFIX`]-marked start second, see below).
//!   Every test process inherits them, and the auto-daemonization spawner
//!   passes them on. A daemon that has both watches that process; once it is
//!   gone, or a process with another start time holds its pid, the daemon
//!   shuts down. This holds when the suite is `SIGKILL`ed: nothing in the
//!   suite has to run.
//!
//!   Without `/proc` (macOS) the suite records
//!   `LC_ALL=C TZ=UTC0 ps -o lstart=` of itself followed by ` UTC`, e.g.
//!   `Tue Nov  3 09:14:05 2026 UTC`: the C locale fixes the English names and
//!   the field order, `TZ=UTC0` makes it independent of the time zone of
//!   whichever process reads it, and the marker tells it apart from the
//!   local-time `lstart` that suites before this rule recorded. The daemon
//!   parses it into seconds since the epoch ([`parse_utc_lstart`]) and
//!   compares it with the owner's start second from the kernel
//!   (`proc_pidinfo(PROC_PIDTBSDINFO)`'s `pbi_start_tvsec`, the value `ps`
//!   formats), so a reused pid ends the daemon as it does on Linux. Both sides
//!   are whole seconds, so a pid reused within the same second as the
//!   suite started still passes; that is the only gap. A value without the
//!   marker, or a start time the daemon cannot read, falls back to the pid's
//!   existence alone (a reused pid then keeps the daemon alive; a misread
//!   never ends a daemon wrongly).
//! - **Home.** Under the test harness only
//!   ([`ah_domain_types::test_harness::under_test_harness`]), the daemon also
//!   watches its `AH_HOME` and the directory holding its PID file. A test that
//!   ends normally drops its `TempDir`, and its daemon goes with it, while the
//!   suite runs on. A directory is watched only once it has been seen to
//!   exist, so a daemon that creates its home is not mistaken for one whose
//!   home went away. A directory that is replaced (removed and created again,
//!   so another inode at the same path) counts as removed: a daemon that
//!   keeps writing into its home re-creates it within the poll interval, and
//!   ten test daemons on one host outlived their tests that way for 17 hours
//!   (`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).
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

/// Marks an owner start time recorded as a UTC `lstart` (see the module
/// documentation).
pub const UTC_LSTART_SUFFIX: &str = " UTC";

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
    /// A watched directory was removed, or removed and created again.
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
        Err(_) => probe_owner_without_procfs(owner),
    }
}

/// Seconds since the Unix epoch of a start time recorded as
/// `LC_ALL=C TZ=UTC0 ps -o lstart=` plus [`UTC_LSTART_SUFFIX`]
/// (`Tue Nov  3 09:14:05 2026 UTC`). Runs of whitespace are insignificant, as
/// `lstart` pads the day of the month. `None` for anything else, including the
/// local-time value of a suite that predates the marker.
pub fn parse_utc_lstart(recorded: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let fields: Vec<&str> = recorded.split_whitespace().collect();
    let [weekday, month, day, time, year, zone] = fields.as_slice() else {
        return None;
    };
    if *zone != UTC_LSTART_SUFFIX.trim() || !WEEKDAYS.contains(weekday) {
        return None;
    }
    let month = MONTHS.iter().position(|name| name == month)? as i64 + 1;
    let number = |text: &str| -> Option<i64> {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let day = number(day)?;
    let year = number(year)?;
    let [hour, minute, second] = time.split(':').collect::<Vec<_>>()[..] else {
        return None;
    };
    let (hour, minute, second) = (number(hour)?, number(minute)?, number(second)?);
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Days from 1970-01-01 to the given proleptic Gregorian date
/// (<https://howardhinnant.github.io/date_algorithms.html#days_from_civil>).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12; // March = 0
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The decision for a live pid without `/proc`: the recorded start against
/// the pid's actual start second. Gone only when both are known and differ.
pub fn owner_state_from_start(recorded: &str, actual_start_secs: Option<i64>) -> OwnerState {
    match (parse_utc_lstart(recorded), actual_start_secs) {
        (Some(recorded), Some(actual)) if recorded != actual => OwnerState::Gone,
        _ => OwnerState::Alive,
    }
}

/// The start of `pid` in whole seconds since the epoch, as the kernel
/// records it; `None` where it cannot be read.
#[cfg(target_os = "macos")]
fn process_start_secs(pid: u32) -> Option<i64> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is a `proc_bsdinfo` of the size passed; the kernel
    // writes at most that many bytes and returns how many it wrote.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: fully written, checked above.
    let info = unsafe { info.assume_init() };
    i64::try_from(info.pbi_start_tvsec).ok()
}

/// The start of `pid` in whole seconds since the epoch: the boot time plus
/// the start tick count, as procps's `lstart` computes it. Only the tests use
/// it on Linux, where the owner is compared in ticks.
#[cfg(all(target_os = "linux", test))]
fn process_start_secs(pid: u32) -> Option<i64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks: i64 = parse_proc_stat(&stat)?.0.parse().ok()?;
    let boot: i64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: `sysconf` reads a constant.
    let hertz = i64::from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as i32);
    (hertz > 0).then(|| boot + ticks / hertz)
}

#[cfg(all(unix, not(any(target_os = "macos", all(target_os = "linux", test)))))]
fn process_start_secs(_pid: u32) -> Option<i64> {
    None
}

/// `ESRCH`, the error a read of an exited process's `/proc` entry returns.
/// Only consulted where `/proc` exists.
#[cfg(unix)]
const ESRCH: i32 = libc::ESRCH;
#[cfg(not(unix))]
const ESRCH: i32 = -1;

#[cfg(unix)]
fn probe_owner_without_procfs(owner: &Owner) -> OwnerState {
    let Ok(pid) = libc::pid_t::try_from(owner.pid) else {
        return OwnerState::Gone;
    };
    // SAFETY: signal 0 only checks that the pid exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if alive {
        owner_state_from_start(&owner.start_time, process_start_secs(owner.pid))
    } else {
        OwnerState::Gone
    }
}

#[cfg(not(unix))]
fn probe_owner_without_procfs(_owner: &Owner) -> OwnerState {
    // No portable check: never end a daemon on a guess.
    OwnerState::Alive
}

/// What a probe of a watched directory found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeProbe {
    /// The path does not exist.
    Gone,
    /// The path exists; with its identity (device and inode) where the
    /// platform has one.
    Present(Option<(u64, u64)>),
    /// It could not be read (a permission problem, a hung mount): no decision.
    Unknown,
}

/// Probe `path` ([`HomeProbe`]). Only "not found" is [`HomeProbe::Gone`].
fn probe_home(path: &Path) -> HomeProbe {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => HomeProbe::Present(identity(&metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HomeProbe::Gone,
        Err(_) => HomeProbe::Unknown,
    }
}

#[cfg(unix)]
fn identity(metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn identity(_metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// The decision of one poll. `seen[i]` is what the last poll that found
/// `binding.homes[i]` saw (its identity, when it has one); it is updated here.
/// A home releases the daemon once it was seen and is then gone, or is found
/// with another identity (replaced). Pure apart from the injected probes.
pub fn poll_once(
    binding: &TestRunBinding,
    seen: &mut [Option<Option<(u64, u64)>>],
    owner_state: impl Fn(&Owner) -> OwnerState,
    probe: impl Fn(&Path) -> HomeProbe,
) -> Option<Release> {
    if let Some(owner) = &binding.owner {
        if owner_state(owner) == OwnerState::Gone {
            return Some(Release::OwnerGone);
        }
    }
    for (home, seen) in binding.homes.iter().zip(seen.iter_mut()) {
        match probe(home) {
            HomeProbe::Gone if seen.is_some() => return Some(Release::HomeRemoved),
            HomeProbe::Gone | HomeProbe::Unknown => {}
            HomeProbe::Present(now) => {
                if let Some(Some(before)) = *seen {
                    if now.is_some_and(|now| now != before) {
                        return Some(Release::HomeRemoved);
                    }
                }
                *seen = Some(now);
            }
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
    let mut seen = vec![None; binding.homes.len()];
    let release = loop {
        if shared.stopped.load(Ordering::Acquire) {
            return;
        }
        if let Some(release) = poll_once(&binding, &mut seen, probe_owner, probe_home) {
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
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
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

    /// Defect C: the macOS owner start time is a `ps -o lstart` string. It
    /// is parsed in the C-locale UTC form the suite records, whatever the
    /// padding, and nothing else is taken for it.
    #[test]
    fn a_utc_lstart_is_parsed_into_epoch_seconds() {
        // 2026-11-03T09:14:05Z, `date -u -d … +%s`.
        assert_eq!(
            parse_utc_lstart("Tue Nov  3 09:14:05 2026 UTC"),
            Some(1_793_697_245)
        );
        assert_eq!(
            parse_utc_lstart(" Tue Nov 3 09:14:05 2026  UTC "),
            Some(1_793_697_245)
        );
        assert_eq!(parse_utc_lstart("Thu Jan  1 00:00:00 1970 UTC"), Some(0));
        assert_eq!(
            parse_utc_lstart("Thu Feb 29 23:59:59 2024 UTC"),
            Some(1_709_251_199)
        );
        // The local-time value of a suite before the marker: not parsed.
        assert_eq!(parse_utc_lstart("Tue Nov  3 09:14:05 2026"), None);
        assert_eq!(parse_utc_lstart("mar. 3 nov. 09:14:05 2026 UTC"), None);
        assert_eq!(parse_utc_lstart("Tue Nov  3 9:14 2026 UTC"), None);
        assert_eq!(parse_utc_lstart("Tue Nov 32 09:14:05 2026 UTC"), None);
        assert_eq!(parse_utc_lstart("987654"), None);
    }

    /// A live pid whose start second differs is a reused pid: gone. One whose
    /// start cannot be compared stays alive.
    #[test]
    fn a_macos_owner_is_compared_by_its_start_second() {
        let recorded = "Tue Nov  3 09:14:05 2026 UTC";
        assert_eq!(
            owner_state_from_start(recorded, Some(1_793_697_245)),
            OwnerState::Alive
        );
        assert_eq!(
            owner_state_from_start(recorded, Some(1_793_697_246)),
            OwnerState::Gone
        );
        assert_eq!(owner_state_from_start(recorded, None), OwnerState::Alive);
        assert_eq!(
            owner_state_from_start("Tue Nov  3 09:14:05 2026", Some(1)),
            OwnerState::Alive,
            "an unmarked (local-time) value is pid-only"
        );
    }

    /// The format the suite records is the one `ps` prints: this process's
    /// `LC_ALL=C TZ=UTC0 ps -o lstart=` plus the marker parses to its start
    /// second as the kernel records it, and `parse_owner` accepts it off
    /// Linux. procps on Linux prints `lstart` as BSD `ps` does. Unix only:
    /// `process_start_secs` and `ps` exist there alone.
    #[cfg(unix)]
    #[test]
    fn the_recorded_ps_lstart_of_this_process_is_its_start_second() {
        let Some(actual) = process_start_secs(std::process::id()) else {
            return; // no start time on this platform
        };
        let output = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &std::process::id().to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .reliable_output()
            .expect("run ps");
        let recorded = format!(
            "{}{UTC_LSTART_SUFFIX}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
        assert_eq!(parse_utc_lstart(&recorded), Some(actual), "{recorded:?}");
        let owner = parse_owner(
            Some(std::ffi::OsStr::new("4242")),
            Some(std::ffi::OsStr::new(&recorded)),
            false,
        )
        .expect("a ps-recorded owner");
        assert_eq!(
            owner_state_from_start(&owner.start_time, Some(actual)),
            OwnerState::Alive
        );
        assert_eq!(
            owner_state_from_start(&owner.start_time, Some(actual + 1)),
            OwnerState::Gone
        );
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
            poll_once(
                &binding,
                &mut [],
                |_| OwnerState::Alive,
                |_| HomeProbe::Unknown
            ),
            None
        );
        assert_eq!(
            poll_once(
                &binding,
                &mut [],
                |_| OwnerState::Gone,
                |_| HomeProbe::Unknown
            ),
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
        let mut seen = vec![None];
        let exists = Cell::new(false);
        let probe = |_: &Path| {
            if exists.get() {
                HomeProbe::Present(Some((1, 7)))
            } else {
                HomeProbe::Gone
            }
        };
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

    /// A home removed and created again between two polls (another inode at
    /// the same path) releases the daemon; one that only changes, or whose
    /// identity the platform does not give, does not, and neither does a
    /// probe that cannot read it.
    #[test]
    fn a_home_replaced_between_polls_releases() {
        let binding = TestRunBinding {
            owner: None,
            homes: vec![PathBuf::from("/t/ah-home")],
        };
        let alive = |_: &Owner| OwnerState::Alive;
        let mut seen = vec![None];
        assert_eq!(
            poll_once(&binding, &mut seen, alive, |_| HomeProbe::Present(Some((
                1, 7
            )))),
            None
        );
        assert_eq!(
            poll_once(&binding, &mut seen, alive, |_| HomeProbe::Unknown),
            None
        );
        assert_eq!(
            poll_once(&binding, &mut seen, alive, |_| HomeProbe::Present(Some((
                1, 7
            )))),
            None
        );
        assert_eq!(
            poll_once(&binding, &mut seen, alive, |_| HomeProbe::Present(Some((
                1, 8
            )))),
            Some(Release::HomeRemoved)
        );

        let mut without_identity = vec![None];
        assert_eq!(
            poll_once(&binding, &mut without_identity, alive, |_| {
                HomeProbe::Present(None)
            }),
            None
        );
        assert_eq!(
            poll_once(&binding, &mut without_identity, alive, |_| {
                HomeProbe::Present(None)
            }),
            None
        );
        assert_eq!(
            poll_once(&binding, &mut without_identity, alive, |_| HomeProbe::Gone),
            Some(Release::HomeRemoved)
        );
    }

    /// The real probe: an existing directory is present with an identity
    /// (on Unix), a missing one is gone, and a directory re-created at the
    /// same path has another identity.
    #[test]
    fn the_probe_reads_presence_and_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("ah-home");
        assert_eq!(probe_home(&home), HomeProbe::Gone);
        std::fs::create_dir(&home).expect("create");
        // The first directory is moved aside, not removed, so its inode stays
        // in use and cannot be handed to the second.
        let first = probe_home(&home);
        assert!(matches!(first, HomeProbe::Present(_)), "{first:?}");
        let moved = dir.path().join("ah-home-old");
        std::fs::rename(&home, &moved).expect("move away");
        std::fs::create_dir(&home).expect("create again");
        let second = probe_home(&home);
        if cfg!(unix) {
            assert_ne!(first, second, "a re-created home has another identity");
        }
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
