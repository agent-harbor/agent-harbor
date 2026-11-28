// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where an on-demand daemon runs on Linux: a transient systemd user service
//! of its own, whose cgroup carries the daemon's memory limit, instead of the
//! cgroup of whichever wrapper happened to start it
//! (`specs/Process-Memory-Bounds.md` PMB-AREQ4, § Placement).
//!
//! On bare-001 (2026-11-25) a daemon an `ah claude` had started stayed in that
//! wrapper's 20 GB transient scope, so no daemon-specific cap applied; this is
//! the parenting model `specs/Live-Upgrades.md` § Who starts the runner gives
//! the daemon on a host with a user manager. Which spawner starts the daemon
//! is still decided by the per-PID-file spawn lock and the daemon's instance
//! lock (`crate::client`); the unit only decides where it runs.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};

use crate::spawn::{UnitEnvironment, UserUnitSpawn};

/// Chooses the placement: `auto` (default), `unit` or `detached`.
pub const PLACEMENT_ENV: &str = "AH_DAEMON_PLACEMENT";

/// The guard component whose cap the unit's limit is derived from.
const COMPONENT: &str = "daemon";

/// How a spawn places the daemon ([`PLACEMENT_ENV`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// A unit when the user manager starts one, else the detached child.
    Auto,
    /// A unit, or the spawn fails.
    Unit,
    /// The detached child in the spawner's cgroup.
    Detached,
}

impl Placement {
    /// The placement `value` names; an unknown value is `Auto`, reported once.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            None | Some("") | Some("auto") => Self::Auto,
            Some("unit") => Self::Unit,
            Some("detached") => Self::Detached,
            Some(other) => {
                warn_once(
                    &UNKNOWN_PLACEMENT_REPORTED,
                    &format!("{PLACEMENT_ENV}={other} is not auto, unit or detached; using auto"),
                );
                Self::Auto
            }
        }
    }
}

static UNKNOWN_PLACEMENT_REPORTED: AtomicBool = AtomicBool::new(false);
static FALLBACK_REPORTED: AtomicBool = AtomicBool::new(false);

fn warn_once(reported: &AtomicBool, message: &str) {
    if !reported.swap(true, Ordering::Relaxed) {
        tracing::warn!("{message}");
    }
}

/// The unit's memory limit and the cap handed to the daemon's own guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryLimit {
    /// The daemon's cap as the spawner resolved it; `None`: no guard.
    pub cap: Option<u64>,
}

impl MemoryLimit {
    /// Resolve the daemon's cap from the environment the daemon will have
    /// (`lookup`) and the memory available to the spawner, as the daemon's
    /// guard would resolve it in the spawner's place.
    pub fn resolve(lookup: impl Fn(&str) -> Option<String>, available: Option<u64>) -> Self {
        let (cap, problem, variable) =
            ah_memory_guard::resolve_component_cap(COMPONENT, lookup, available);
        if let Some(problem) = problem {
            tracing::warn!("{variable}: {problem}");
        }
        Self { cap }
    }

    /// The unit's properties: `MemoryMax` a quarter above the cap, so the
    /// guard sheds and exits first and the kernel is the backstop, and no
    /// swap. No limit when the guard is off.
    pub fn properties(&self) -> Vec<String> {
        match self.cap {
            Some(cap) => vec![
                format!("MemoryMax={}", cap.saturating_add(cap / 4)),
                "MemorySwapMax=0".to_string(),
            ],
            None => Vec::new(),
        }
    }

    /// The daemon's cap, as bytes, for its own guard. Inside the unit the
    /// guard's default (a share of the lowest `memory.max` on its cgroup
    /// path) would be a quarter of the unit's limit, and a percentage would
    /// be taken of it too, so the resolved value replaces either.
    pub fn guard_value(&self) -> Option<(OsString, OsString)> {
        self.cap.map(|cap| {
            (
                OsString::from(ah_memory_guard::component_cap_env(COMPONENT)),
                OsString::from(cap.to_string()),
            )
        })
    }
}

/// The unit name for spawn number `attempt` (in this process) of the daemon
/// whose PID file is `pid_file`, by the process `spawner_pid`. One per spawn:
/// a hot upgrade's predecessor and successor overlap, and a daemon respawned
/// after it died during initialisation must not take over the first one's
/// name, which the manager may still hold while it stops what is left in it
/// (AH-MEM-CAP MEM8: both ran as one unit on nixos-ci-bare-003, 2026-11-26).
pub fn unit_name(pid_file: &Path, spawner_pid: u32, attempt: u64) -> String {
    let digest = Sha256::digest(pid_file.as_os_str().as_encoded_bytes());
    format!(
        "ah-daemon-{}-{spawner_pid}-{attempt}",
        &hex::encode(digest)[..16]
    )
}

/// Counts the spawns of this process, for [`unit_name`].
static SPAWNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the spawner runs under the test harness: nextest's own marker, or
/// the one `scripts/run-test-suite.sh` exports.
const TEST_HARNESS_MARKERS: &[&str] = &["NEXTEST", "AH_TEST_HARNESS"];

/// The placement the spawn's environment (`lookup`) chooses: the one
/// [`PLACEMENT_ENV`] names, else detached under the test harness, else
/// [`Placement::Auto`].
///
/// A test's daemon stays the test's child, inside the test run's cgroup,
/// where the harness ends it with the test. In a unit of its own it escaped
/// that and outlived its test by hours (AH-MEM-CAP MEM8, nixos-ci-bare-003,
/// 2026-11-26), with the test's temporary home about to be removed under it.
/// A test that is about the placement names one.
pub fn chosen_placement(lookup: &impl Fn(&str) -> Option<String>) -> Placement {
    match lookup(PLACEMENT_ENV) {
        Some(value) => Placement::parse(Some(&value)),
        None if TEST_HARNESS_MARKERS
            .iter()
            .any(|marker| lookup(marker).is_some_and(|value| !value.is_empty())) =>
        {
            Placement::Detached
        }
        None => Placement::Auto,
    }
}

/// What [`start`] needs of the spawn.
pub struct DaemonSpawn<'a> {
    pub pid_file: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    /// `env` is the whole environment rather than values over this process's.
    pub exact_env: bool,
}

/// A daemon started as the main process of a user unit of its own.
///
/// No readiness pipe crosses `systemd-run`, so the client that started it
/// learns that it died during initialisation by watching this process
/// ([`StartedUnit::alive`]); before it did, such a daemon was waited for until
/// the discovery deadline (120 s), with the spawn lock held, and never
/// respawned (AH-MEM-CAP MEM7, `specs/Auto-Daemonization.md` § On-demand
/// spawn).
#[derive(Debug)]
pub struct StartedUnit {
    /// The unit's name, without `.service`.
    pub unit: String,
    /// Its main process: the daemon.
    pub pid: u32,
    /// A pidfd of that process where the kernel offers one (Linux 5.3+): it
    /// stays bound to this process, so a pid reused after it exits is not
    /// taken for it.
    #[cfg(target_os = "linux")]
    pidfd: Option<std::os::fd::OwnedFd>,
    /// Its program had already ended when the unit was asked for its main
    /// process ([`crate::spawn::UnitEndedAtStart`]).
    ended_at_start: bool,
}

impl StartedUnit {
    /// The unit `unit` whose main process is `pid`, watched from now on.
    pub fn new(unit: String, pid: u32) -> Self {
        Self {
            unit,
            pid,
            #[cfg(target_os = "linux")]
            pidfd: open_pidfd(pid),
            ended_at_start: false,
        }
    }

    /// The unit `unit`, whose daemon ended before it could be watched: a
    /// death during initialisation like any other.
    pub fn ended_at_start(unit: String) -> Self {
        Self {
            unit,
            pid: 0,
            #[cfg(target_os = "linux")]
            pidfd: None,
            ended_at_start: true,
        }
    }

    /// Whether the daemon process is still running. Without a pidfd, a
    /// process that `kill(pid, 0)` finds (or may not signal) counts as alive.
    pub fn alive(&self) -> bool {
        if self.ended_at_start {
            return false;
        }
        #[cfg(target_os = "linux")]
        if let Some(pidfd) = &self.pidfd {
            use std::os::fd::AsRawFd;
            let mut poll = libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, no wait; a pidfd turns readable once
            // its process has exited (pidfd_open(2)).
            let ready = unsafe { libc::poll(&mut poll, 1, 0) };
            return !(ready > 0 && poll.revents & libc::POLLIN != 0);
        }
        process_exists(self.pid)
    }

    /// How the unit ended, as the user manager reports it (`ActiveState`,
    /// `Result`, `ExecMainStatus`), for the error that reports a daemon that
    /// died; empty once the manager has collected the unit.
    pub fn end_state(&self) -> String {
        // `systemctl --user` is the Linux user manager, and `ah-process-output`
        // is a Unix-only dependency of this crate (Cargo.toml): the module is
        // built on every platform, so the call is Unix-only too, and elsewhere
        // there is no unit to ask (release dry run 45768959783, Windows x64).
        #[cfg(unix)]
        {
            use ah_process_output::ReliableOutput as _;
            let output = std::process::Command::new("systemctl")
                .args([
                    "--user",
                    "show",
                    "--property=ActiveState",
                    "--property=Result",
                    "--property=ExecMainStatus",
                ])
                .arg(format!("{}.service", self.unit))
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .reliable_output();
            match output {
                Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            }
        }
        #[cfg(not(unix))]
        {
            String::new()
        }
    }
}

#[cfg(target_os = "linux")]
fn open_pidfd(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor
    // or -1 (pidfd_open(2)).
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    // SAFETY: a non-negative result is a descriptor this process now owns.
    (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 checks for the process without sending anything.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Off Unix no unit is ever started, so nothing asks.
#[cfg(not(unix))]
fn process_exists(_pid: u32) -> bool {
    true
}

/// Start the daemon `spawn` describes in a user unit of its own, when
/// [`PLACEMENT_ENV`] allows it. `Ok(Some(unit))`: started; `Ok(None)`: not
/// placed, the caller starts the detached child; an error only for `unit`,
/// which allows no fallback.
pub fn start(spawn: &DaemonSpawn<'_>) -> Result<Option<StartedUnit>> {
    let lookup_env = |name: &str| -> Option<String> {
        spawn
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == OsStr::new(name))
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .or_else(|| (!spawn.exact_env).then(|| std::env::var(name).ok()).flatten())
    };
    let placement = chosen_placement(&lookup_env);
    if placement == Placement::Detached {
        return Ok(None);
    }
    if !cfg!(target_os = "linux") {
        if placement == Placement::Unit {
            bail!("{PLACEMENT_ENV}=unit: no systemd user manager hosts a unit on this platform");
        }
        return Ok(None);
    }
    let limit = MemoryLimit::resolve(lookup_env, ah_memory_guard::available_memory());
    let mut env = spawn.env.to_vec();
    if let Some(value) = limit.guard_value() {
        env.push(value);
    }
    let properties = limit.properties();
    let attempt = SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let unit = unit_name(spawn.pid_file, std::process::id(), attempt);
    let log = crate::spawn::daemon_log_file_from_args(spawn.args)
        .unwrap_or_else(|| PathBuf::from("/dev/null"));
    let working_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let env_file = spawn.pid_file.with_file_name(format!("{unit}.env"));
    let started = crate::spawn::spawn_in_user_unit(&UserUnitSpawn {
        unit: &unit,
        args: spawn.args.to_vec(),
        log: &log,
        working_dir: &working_dir,
        env_file: &env_file,
        environment: if spawn.exact_env {
            UnitEnvironment::Exact(&env)
        } else {
            UnitEnvironment::Inherited(&env)
        },
        properties: &properties,
    });
    match started {
        Ok(pid) => {
            tracing::info!(
                unit,
                pid,
                memory_max = ?properties.first(),
                "started the daemon in a user unit of its own"
            );
            Ok(Some(StartedUnit::new(unit, pid)))
        }
        // The daemon died before the manager could name its main process:
        // reported to the spawner as a death, which it respawns, rather than
        // as a unit that could not be started (which `auto` would answer with
        // a detached child, outside the daemon's cgroup).
        Err(error) if error.downcast_ref::<crate::spawn::UnitEndedAtStart>().is_some() => {
            tracing::warn!(unit, "the daemon's unit ended as it started");
            Ok(Some(StartedUnit::ended_at_start(unit)))
        }
        Err(error) if placement == Placement::Auto => {
            warn_once(
                &FALLBACK_REPORTED,
                &format!(
                    "could not start the daemon in a user unit ({error:#}); starting it as a \
                     detached child, which stays in this process's cgroup"
                ),
            );
            Ok(None)
        }
        Err(error) => Err(error.context(format!("{PLACEMENT_ENV}=unit"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn lookup<'a>(values: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| values.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
    }

    /// The daemon's default is a quarter of the host between 4 GiB and 8 GiB;
    /// the unit's limit is a quarter above it, and the daemon is told the cap
    /// in bytes.
    #[test]
    fn the_unit_limit_is_a_quarter_above_the_daemons_cap() {
        let limit = MemoryLimit::resolve(lookup(&[]), Some(64 * GIB));
        assert_eq!(limit.cap, Some(8 * GIB));
        assert_eq!(
            limit.properties(),
            [
                format!("MemoryMax={}", 10 * GIB),
                "MemorySwapMax=0".to_string()
            ]
        );
        assert_eq!(
            limit.guard_value(),
            Some((
                OsString::from("AH_MEMORY_CAP_DAEMON"),
                OsString::from((8 * GIB).to_string())
            ))
        );
        // A small host still gives the daemon its 4 GiB floor.
        let small = MemoryLimit::resolve(lookup(&[]), Some(8 * GIB));
        assert_eq!(small.cap, Some(4 * GIB));
    }

    /// A percentage is taken of the spawner's memory, not of the unit's.
    #[test]
    fn a_percentage_is_resolved_by_the_spawner() {
        let limit = MemoryLimit::resolve(lookup(&[("AH_MEMORY_CAP", "10%")]), Some(10 * GIB));
        assert_eq!(limit.cap, Some(GIB));
    }

    /// `off` starts the unit without a limit and leaves the guard off.
    #[test]
    fn off_sets_no_limit() {
        let limit = MemoryLimit::resolve(lookup(&[("AH_MEMORY_CAP_DAEMON", "off")]), Some(GIB));
        assert_eq!(limit.cap, None);
        assert!(limit.properties().is_empty());
        assert_eq!(limit.guard_value(), None);
    }

    /// One unit per spawn, the same prefix for the same daemon.
    #[test]
    fn units_differ_per_spawn_and_name_the_daemon() {
        let a = unit_name(Path::new("/run/user/1/ah/server.pid"), 10, 0);
        let b = unit_name(Path::new("/run/user/1/ah/server.pid"), 11, 0);
        let c = unit_name(Path::new("/run/user/1/other/server.pid"), 10, 0);
        let respawn = unit_name(Path::new("/run/user/1/ah/server.pid"), 10, 1);
        assert_ne!(a, respawn, "a respawn takes over the first unit's name");
        assert_ne!(a, b);
        assert_eq!(a[..a.len() - 3], b[..b.len() - 3]);
        assert_ne!(a[..26], c[..26]);
        assert!(a.starts_with("ah-daemon-"));
    }

    /// Under the test harness a daemon stays detached, inside the test's
    /// cgroup, unless the spawn names a placement.
    #[test]
    fn a_test_harness_spawn_is_detached_unless_a_placement_is_named() {
        assert_eq!(chosen_placement(&lookup(&[])), Placement::Auto);
        assert_eq!(
            chosen_placement(&lookup(&[("NEXTEST", "1")])),
            Placement::Detached
        );
        assert_eq!(
            chosen_placement(&lookup(&[("AH_TEST_HARNESS", "1")])),
            Placement::Detached
        );
        assert_eq!(
            chosen_placement(&lookup(&[("NEXTEST", "1"), (PLACEMENT_ENV, "unit")])),
            Placement::Unit
        );
        assert_eq!(
            chosen_placement(&lookup(&[("NEXTEST", "")])),
            Placement::Auto
        );
    }

    #[test]
    fn the_placement_is_auto_unless_named() {
        assert_eq!(Placement::parse(None), Placement::Auto);
        assert_eq!(Placement::parse(Some("unit")), Placement::Unit);
        assert_eq!(Placement::parse(Some("detached")), Placement::Detached);
        assert_eq!(Placement::parse(Some("bogus")), Placement::Auto);
    }
}
