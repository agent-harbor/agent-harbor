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

/// The unit name for a spawn of the daemon whose PID file is `pid_file`, by
/// the process `spawner_pid`. One per spawn: a hot upgrade's predecessor and
/// successor overlap.
pub fn unit_name(pid_file: &Path, spawner_pid: u32) -> String {
    let digest = Sha256::digest(pid_file.as_os_str().as_encoded_bytes());
    format!("ah-daemon-{}-{spawner_pid}", &hex::encode(digest)[..16])
}

/// What [`start`] needs of the spawn.
pub struct DaemonSpawn<'a> {
    pub pid_file: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    /// `env` is the whole environment rather than values over this process's.
    pub exact_env: bool,
}

/// Start the daemon `spawn` describes in a user unit of its own, when
/// [`PLACEMENT_ENV`] allows it. `Ok(Some(pid))`: started, its main pid;
/// `Ok(None)`: not placed, the caller starts the detached child; an error only
/// for `unit`, which allows no fallback.
pub fn start(spawn: &DaemonSpawn<'_>) -> Result<Option<u32>> {
    let lookup_env = |name: &str| -> Option<String> {
        spawn
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == OsStr::new(name))
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .or_else(|| (!spawn.exact_env).then(|| std::env::var(name).ok()).flatten())
    };
    let placement = Placement::parse(lookup_env(PLACEMENT_ENV).as_deref());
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
    let unit = unit_name(spawn.pid_file, std::process::id());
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
            Ok(Some(pid))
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
        let a = unit_name(Path::new("/run/user/1/ah/server.pid"), 10);
        let b = unit_name(Path::new("/run/user/1/ah/server.pid"), 11);
        let c = unit_name(Path::new("/run/user/1/other/server.pid"), 10);
        assert_ne!(a, b);
        assert_eq!(a[..a.len() - 3], b[..b.len() - 3]);
        assert_ne!(a[..26], c[..26]);
        assert!(a.starts_with("ah-daemon-"));
    }

    #[test]
    fn the_placement_is_auto_unless_named() {
        assert_eq!(Placement::parse(None), Placement::Auto);
        assert_eq!(Placement::parse(Some("unit")), Placement::Unit);
        assert_eq!(Placement::parse(Some("detached")), Placement::Detached);
        assert_eq!(Placement::parse(Some("bogus")), Placement::Auto);
    }
}
