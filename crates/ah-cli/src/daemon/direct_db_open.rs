// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a client may open the daemon's database (`daemon.sqlite`) itself.
//!
//! A second process that opens `daemon.sqlite` maps its WAL index
//! (`daemon.sqlite-shm`) too, read-only opens included. A daemon recorded
//! under a tracer (CodeTracer's MCR) keeps a private copy of that mapping, and
//! the recorder refuses the whole recording when another process opens it
//! (FATAL XW-3). Until every client reaches the daemon's data through its API
//! (`specs/Auto-Daemonization.md` § _Clients and the daemon's database_), the
//! direct opens are refused while a daemon holds its instance lock:
//!
//! - a fallback, taken only because the daemon did not answer, is refused
//!   always: the daemon is running, so the database is its;
//! - a primary path (a launch registering its session row, `ah session cost`
//!   reading plan usage) is refused only when [`DIRECT_DB_OPEN_ENV`] is
//!   `refuse`, which a harness that records the daemon sets. Refused always,
//!   every launch would register no session row.

use std::path::Path;

/// `refuse`: a client opens the daemon's database itself on no path while a
/// daemon holds its instance lock. Unset (or anything else): only the
/// fallbacks are refused.
pub(crate) const DIRECT_DB_OPEN_ENV: &str = "AH_DAEMON_DB_DIRECT_OPEN";

/// What kind of direct open is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectDbOpen {
    /// Taken only because the daemon did not answer.
    Fallback,
    /// The path's normal way to its data.
    Primary,
}

/// Why `what` must not open the daemon's database itself now, or `None`
/// when it may. Reads the active PID file and [`DIRECT_DB_OPEN_ENV`].
pub(crate) fn direct_daemon_db_open_refusal(what: &str, kind: DirectDbOpen) -> Option<String> {
    let setting = std::env::var(DIRECT_DB_OPEN_ENV).ok();
    direct_daemon_db_open_refusal_at(
        &crate::daemon::resolve_active_pid_file_path(),
        what,
        kind,
        setting.as_deref(),
    )
}

/// [`direct_daemon_db_open_refusal`] for the daemon of `pid_file` and the
/// [`DIRECT_DB_OPEN_ENV`] value `setting`.
pub(crate) fn direct_daemon_db_open_refusal_at(
    pid_file: &Path,
    what: &str,
    kind: DirectDbOpen,
    setting: Option<&str>,
) -> Option<String> {
    let refuse_every_path = setting.is_some_and(|value| value.trim() == "refuse");
    if kind == DirectDbOpen::Primary && !refuse_every_path {
        return None;
    }
    if !ah_server::pidfile::daemon_instance_running(pid_file) {
        return None;
    }
    let daemon = match crate::daemon::read_pid_file_opt(pid_file).ok().flatten() {
        Some(recorded) => format!("pid {}, recorded in {}", recorded.pid, pid_file.display()),
        None => format!(
            "it holds {} and has not written {} yet",
            ah_server::pidfile::instance_lock_path(pid_file).display(),
            pid_file.display()
        ),
    };
    let why = match kind {
        DirectDbOpen::Fallback => "the daemon owns its database while it runs".to_string(),
        DirectDbOpen::Primary => format!("{DIRECT_DB_OPEN_ENV}=refuse is set"),
    };
    Some(format!(
        "{what}: not opening the daemon's database directly, because a daemon is running \
         ({daemon}) and {why}; a second process opening daemon.sqlite ends a recording of \
         that daemon"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn write_pid_file(path: &Path, pid: u32) {
        crate::daemon::write_pid_file_atomic(
            path,
            &crate::daemon::DaemonPidFile {
                pid,
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: path.with_extension("sock"),
                ..Default::default()
            },
        )
        .expect("write PID file");
    }

    /// No daemon holds the instance lock: every direct open may go ahead,
    /// whatever the setting (a host with no daemon still registers sessions).
    #[test]
    #[serial_test::parallel(env)]
    fn with_no_daemon_running_nothing_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("server.pid");
        write_pid_file(&pid_file, 4242);
        for kind in [DirectDbOpen::Fallback, DirectDbOpen::Primary] {
            for setting in [None, Some("refuse")] {
                assert_eq!(
                    direct_daemon_db_open_refusal_at(&pid_file, "reading", kind, setting),
                    None,
                    "{kind:?} with {setting:?}"
                );
            }
        }
    }

    /// A daemon holds the instance lock: a fallback is refused, with a
    /// message that names the caller, the daemon's pid and its PID file. A
    /// primary path is refused only when `AH_DAEMON_DB_DIRECT_OPEN=refuse`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn while_a_daemon_runs_fallbacks_are_refused_and_primary_paths_on_request() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("server.pid");
        write_pid_file(&pid_file, 4242);
        let lock = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("take the instance lock")
        .expect("no other holder");

        let refusal = direct_daemon_db_open_refusal_at(
            &pid_file,
            "reading the account limits",
            DirectDbOpen::Fallback,
            None,
        )
        .expect("a fallback is refused while a daemon runs");
        for named in [
            "reading the account limits",
            "pid 4242",
            pid_file.to_str().expect("utf-8 path"),
            "not opening the daemon's database",
        ] {
            assert!(refusal.contains(named), "missing {named:?}: {refusal}");
        }

        assert_eq!(
            direct_daemon_db_open_refusal_at(
                &pid_file,
                "registering the session",
                DirectDbOpen::Primary,
                None,
            ),
            None,
            "a primary path is not refused unless asked"
        );
        let refusal = direct_daemon_db_open_refusal_at(
            &pid_file,
            "registering the session",
            DirectDbOpen::Primary,
            Some("refuse"),
        )
        .expect("a primary path is refused with AH_DAEMON_DB_DIRECT_OPEN=refuse");
        assert!(refusal.contains(DIRECT_DB_OPEN_ENV), "{refusal}");
        drop(lock);
    }
}
