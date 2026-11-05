// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon that has been displaced leaves (`specs/Live-Upgrades.md`
//! § Daemon replacement (LU-M2), "A displaced daemon leaves").
//!
//! A daemon owns its coordinates (the PID file, its instance lock, the socket
//! paths it advertises) for its whole life, and its shutdown sequence is the
//! only thing that releases them. When they are taken over while it runs (the
//! instance-lock file removed or replaced and a second daemon locking the new
//! file, or another daemon writing the PID file), nothing used to tell it: it
//! went on running, unreachable, beside its successor. On nixos-ci-bare-001
//! three such primaries ran for hours on the primary's socket paths until
//! someone sent them SIGTERM
//! (issue `2026-11-04-replaced-primary-daemons-keep-running-for-hours`).
//!
//! [`wait_until_displaced_and_idle`] checks ownership periodically. A daemon
//! that finds it no longer owns its coordinates logs who displaced it, waits
//! until it has no live child process left (a session it still serves ends
//! first), and then returns, which runs the ordinary shutdown sequence. That
//! sequence releases only what this daemon still owns
//! (`remove_daemon_pid_file_if_owned`, the socket cleanup's inode check).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_server::pidfile::{
    DaemonInstanceLock, acquire_instance_lock, daemon_instance_running, is_pid_alive,
    read_pid_file_opt,
};
use tracing::{info, warn};

/// Seconds between ownership checks; `0` disables the check.
pub(crate) const DISPLACEMENT_CHECK_ENV: &str = "AH_DAEMON_DISPLACEMENT_CHECK_SECS";

/// Default interval between ownership checks: displacement is rare, and a
/// displaced daemon harms nothing in the seconds before it notices.
const DEFAULT_DISPLACEMENT_CHECK: Duration = Duration::from_secs(30);

/// Test hook: when set to N, the daemon starts a `sleep N` child at startup,
/// so a test can displace a daemon that still has a child.
pub(crate) const TEST_CHILD_SECS_ENV: &str = "AH_DAEMON_TEST_CHILD_SECS";

/// What an ownership check found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ownership {
    /// This daemon owns its coordinates.
    Owner,
    /// Its instance-lock file is gone or replaced, and no other process holds
    /// a lock on what is there now: nothing displaced it, the file was only
    /// lost. The daemon takes the lock again and stays.
    LockFileLost,
    /// Another process owns the coordinates; the reason says which.
    Displaced(String),
}

/// Whether this daemon still owns its coordinates.
pub(crate) fn ownership(lock: &DaemonInstanceLock, pid_file: &Path, own_pid: u32) -> Ownership {
    if !lock.still_at(pid_file) {
        // A missing or replaced file alone is not a successor: one that
        // started holds the lock on the file now there.
        if !daemon_instance_running(pid_file) {
            return Ownership::LockFileLost;
        }
        return Ownership::Displaced(format!(
            "another process holds the instance lock on {}, which replaced the file this \
             daemon locked",
            ah_server::pidfile::instance_lock_path(pid_file).display()
        ));
    }
    match read_pid_file_opt(pid_file) {
        Ok(Some(pf)) if pf.pid != own_pid && is_pid_alive(pf.pid) => Ownership::Displaced(format!(
            "its PID file {} names the live process {}",
            pid_file.display(),
            pf.pid
        )),
        _ => Ownership::Owner,
    }
}

/// The live (non-zombie) child processes of `pid`, from `/proc`; `None` where
/// that cannot be read (not Linux).
pub(crate) fn live_children(pid: u32) -> Option<Vec<u32>> {
    #[cfg(target_os = "linux")]
    {
        let mut children = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let Some(child) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{child}/stat")) else {
                continue;
            };
            // `pid (comm) state ppid …`: the fields after the last `)`.
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let (Some(state), Some(ppid)) = (fields.next(), fields.next()) else {
                continue;
            };
            if state != "Z" && ppid.parse::<u32>().ok() == Some(pid) {
                children.push(child);
            }
        }
        Some(children)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// The interval from [`DISPLACEMENT_CHECK_ENV`], or `None` when disabled.
pub(crate) fn check_interval() -> Option<Duration> {
    let Ok(raw) = std::env::var(DISPLACEMENT_CHECK_ENV) else {
        return Some(DEFAULT_DISPLACEMENT_CHECK);
    };
    match raw.trim().parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => {
            warn!(
                value = %raw,
                "{DISPLACEMENT_CHECK_ENV} is not a number of seconds; checking every {}s",
                DEFAULT_DISPLACEMENT_CHECK.as_secs()
            );
            Some(DEFAULT_DISPLACEMENT_CHECK)
        }
    }
}

/// Resolves once this daemon is displaced and has no live child process
/// left, with the reason; never resolves when checking is disabled or this
/// daemon stays the owner. Where children cannot be counted (not Linux) a
/// displaced daemon keeps running, as before, and says so once.
pub(crate) async fn wait_until_displaced_and_idle(
    lock: &DaemonInstanceLock,
    pid_file: PathBuf,
) -> String {
    let Some(interval) = check_interval() else {
        return std::future::pending().await;
    };
    let own_pid = std::process::id();
    let mut reported: Option<String> = None;
    let mut reported_children: Option<usize> = None;
    // A lock taken again after its file was lost: checked instead of the
    // original from then on, and held until this future ends with the
    // shutdown.
    let mut retaken: Option<DaemonInstanceLock> = None;
    loop {
        tokio::time::sleep(interval).await;
        let reason = match ownership(retaken.as_ref().unwrap_or(lock), &pid_file, own_pid) {
            Ownership::Owner => continue,
            Ownership::LockFileLost => {
                match acquire_instance_lock(&pid_file, std::time::Instant::now()).await {
                    Ok(Some(lock)) => {
                        warn!(
                            pid_file = %pid_file.display(),
                            "this daemon's instance-lock file was removed or replaced and nobody \
                             holds it; took the lock again"
                        );
                        retaken = Some(lock);
                    }
                    // Another process took it first; the next check sees it.
                    Ok(None) => {}
                    Err(error) => {
                        warn!(%error, "could not take this daemon's instance lock again");
                    }
                }
                continue;
            }
            Ownership::Displaced(reason) => reason,
        };
        if reported.as_deref() != Some(reason.as_str()) {
            warn!(
                pid_file = %pid_file.display(),
                %reason,
                "this daemon has been displaced: {reason}; it leaves once its children are gone"
            );
            reported = Some(reason.clone());
        }
        match live_children(own_pid) {
            Some(children) if children.is_empty() => return reason,
            Some(children) => {
                if reported_children != Some(children.len()) {
                    info!(
                        children = ?children,
                        "the displaced daemon waits for its child processes to end"
                    );
                    reported_children = Some(children.len());
                }
            }
            None => {
                if reported_children.is_none() {
                    warn!(
                        "the displaced daemon cannot count its child processes (no readable \
                         /proc); it keeps running until it is stopped"
                    );
                    reported_children = Some(usize::MAX);
                }
            }
        }
    }
}

/// [`TEST_CHILD_SECS_ENV`]: start a `sleep N` child, reaped in the background.
pub(crate) fn spawn_test_child_if_requested() {
    let Some(secs) = std::env::var(TEST_CHILD_SECS_ENV).ok().filter(|raw| !raw.is_empty()) else {
        return;
    };
    match tokio::process::Command::new("sleep").arg(&secs).spawn() {
        Ok(mut child) => {
            warn!(
                secs,
                pid = child.id(),
                "test hook: the daemon started a child process"
            );
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
        Err(error) => warn!(%error, "test hook: could not start the daemon's child process"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lock whose file is removed, or replaced by a new file, no longer
    /// holds its daemon's coordinates; one left alone does.
    #[tokio::test]
    async fn a_removed_or_replaced_lock_file_is_a_displacement() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let lock = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .unwrap()
        .expect("take the instance lock");
        let own = std::process::id();
        assert_eq!(ownership(&lock, &pid_file, own), Ownership::Owner);

        // Removed, or replaced by a file nobody locks: lost, not displaced.
        let lock_path = ah_server::pidfile::instance_lock_path(&pid_file);
        std::fs::remove_file(&lock_path).unwrap();
        assert_eq!(ownership(&lock, &pid_file, own), Ownership::LockFileLost);
        std::fs::write(&lock_path, b"").unwrap();
        assert_eq!(ownership(&lock, &pid_file, own), Ownership::LockFileLost);

        // Another holder on the new file: displaced.
        let successor = std::fs::File::open(&lock_path).unwrap();
        fs2::FileExt::lock_exclusive(&successor).unwrap();
        assert!(matches!(
            ownership(&lock, &pid_file, own),
            Ownership::Displaced(_)
        ));
    }

    /// A PID file naming another live process displaces this daemon; one
    /// naming this process or a dead one does not.
    #[tokio::test]
    async fn a_pid_file_naming_another_live_process_is_a_displacement() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let lock = acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .unwrap()
        .expect("take the instance lock");
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let write = |pid: u32| {
            std::fs::write(
                &pid_file,
                format!(
                    r#"{{"pid":{pid},"version":"t","started_at":"2026-11-05T00:00:00Z","control_sock":"/nonexistent"}}"#
                ),
            )
            .unwrap()
        };
        write(std::process::id());
        let mine = ownership(&lock, &pid_file, std::process::id());
        write(other.id());
        let others = ownership(&lock, &pid_file, std::process::id());
        let _ = other.kill();
        let _ = other.wait();
        let dead = ownership(&lock, &pid_file, std::process::id());
        assert_eq!(mine, Ownership::Owner);
        assert!(matches!(others, Ownership::Displaced(_)), "{others:?}");
        assert_eq!(dead, Ownership::Owner);
    }

    /// This process's children include a `sleep` it started, and not once
    /// that has been reaped.
    #[cfg(target_os = "linux")]
    #[test]
    fn live_children_lists_running_children_only() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let listed = live_children(std::process::id()).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(listed.contains(&child.id()), "{listed:?}");
        assert!(!live_children(std::process::id()).unwrap().contains(&child.id()));
    }
}
