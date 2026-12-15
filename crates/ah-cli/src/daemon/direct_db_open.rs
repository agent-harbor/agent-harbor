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

/// Whether an optional `what` skips its direct open of the daemon's database:
/// a [`DirectDbOpen::Primary`] refusal, logged as a warning. The callers are
/// the launch's best-effort opens (notification queue, account affinity,
/// prompt snapshot, the monitor's write probe), which already degrade when
/// the database cannot be opened.
pub(crate) fn skip_direct_daemon_db_open(what: &str) -> bool {
    match direct_daemon_db_open_refusal(what, DirectDbOpen::Primary) {
        Some(refusal) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "direct_db_open",
                "{refusal}; going on without it"
            );
            true
        }
        None => false,
    }
}

/// [`skip_direct_daemon_db_open`] for the launch's probe of whether the
/// agent's own monitor can write the daemon database
/// (`agent::start::own_monitor_can_record`). Kept here, not inline, so
/// `agent/start.rs` stays under the repository's 1 MiB file limit.
pub(crate) fn skip_monitor_write_probe() -> bool {
    skip_direct_daemon_db_open(
        "probing whether the agent's own monitor can write the daemon database",
    )
}

/// [`skip_direct_daemon_db_open`] for the session-record check before the
/// monitor bootstrap (`agent::start::bootstrapped_monitor_cannot_resolve`):
/// a database this process may not open while a daemon runs
/// (`AH_DAEMON_DB_DIRECT_OPEN=refuse`) proves nothing about the record.
pub(crate) fn skip_monitor_bootstrap_check() -> bool {
    skip_direct_daemon_db_open("checking the session record before the monitor bootstrap")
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

/// A daemon that holds its instance lock beside a WAL `daemon.sqlite`, with
/// `AH_DAEMON_DB_DIRECT_OPEN=refuse` set, and a watch that reports whether a
/// path opened the database. A WAL database removes its `-shm` and `-wal`
/// when its last connection closes, so the watch observes the opens as they
/// happen (inotify on the directory) instead of looking for files afterwards.
/// The fixture sets process environment variables, so its tests run
/// `#[serial_test::serial(env)]`.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod test_support {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const ENV: [&str; 3] = [
        "AH_DAEMON_PID_FILE",
        "AH_DAEMON_DB_PATH",
        super::DIRECT_DB_OPEN_ENV,
    ];

    pub(crate) struct RefusingDaemon {
        _dir: tempfile::TempDir,
        pub(crate) database: PathBuf,
        _lock: ah_server::pidfile::DaemonInstanceLock,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
        inotify: libc::c_int,
    }

    impl RefusingDaemon {
        pub(crate) async fn start() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let database = dir.path().join("daemon.sqlite");
            let pid_file = dir.path().join("server.pid");
            // A migrated WAL database, as the daemon leaves it.
            let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
                .await
                .expect("create the daemon database");
            db.close().await;
            crate::daemon::write_pid_file_atomic(
                &pid_file,
                &crate::daemon::DaemonPidFile {
                    pid: std::process::id(),
                    version: "test".to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    control_sock: dir.path().join("daemon.sock"),
                    ..Default::default()
                },
            )
            .expect("write PID file");
            let lock = ah_server::pidfile::acquire_instance_lock(
                &pid_file,
                Instant::now() + Duration::from_secs(5),
            )
            .await
            .expect("take the instance lock")
            .expect("no other holder");
            let saved = ENV.iter().map(|name| (*name, std::env::var_os(name))).collect();
            // SAFETY: the tests that use this fixture run serially over `env`.
            unsafe {
                std::env::set_var("AH_DAEMON_PID_FILE", &pid_file);
                std::env::set_var("AH_DAEMON_DB_PATH", &database);
                std::env::set_var(super::DIRECT_DB_OPEN_ENV, "refuse");
            }
            // SAFETY: plain inotify syscalls on a descriptor this fixture owns.
            let inotify = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            assert!(
                inotify >= 0,
                "inotify_init1: {}",
                std::io::Error::last_os_error()
            );
            let dir_c = CString::new(dir.path().as_os_str().as_bytes()).expect("dir path");
            let watch = unsafe {
                libc::inotify_add_watch(inotify, dir_c.as_ptr(), libc::IN_OPEN | libc::IN_CREATE)
            };
            assert!(
                watch >= 0,
                "inotify_add_watch: {}",
                std::io::Error::last_os_error()
            );
            Self {
                _dir: dir,
                database,
                _lock: lock,
                saved,
                inotify,
            }
        }

        /// The names of the `daemon.sqlite*` files opened or created since the
        /// last call (the fixture's own setup is drained by `start`).
        pub(crate) fn database_opens(&self) -> Vec<String> {
            let mut names = Vec::new();
            let mut buffer = [0_u8; 8192];
            loop {
                // SAFETY: reading inotify events into a local buffer.
                let read =
                    unsafe { libc::read(self.inotify, buffer.as_mut_ptr().cast(), buffer.len()) };
                if read <= 0 {
                    break;
                }
                let mut offset = 0;
                while offset < read as usize {
                    // SAFETY: the kernel writes whole `inotify_event` records.
                    let event =
                        unsafe { &*(buffer.as_ptr().add(offset) as *const libc::inotify_event) };
                    let name_start = offset + std::mem::size_of::<libc::inotify_event>();
                    let name = &buffer[name_start..name_start + event.len as usize];
                    let name = String::from_utf8_lossy(name).trim_end_matches('\0').to_string();
                    if name.starts_with("daemon.sqlite") {
                        names.push(name);
                    }
                    offset = name_start + event.len as usize;
                }
            }
            names
        }

        pub(crate) fn assert_untouched(&self, path: &str) {
            let opens = self.database_opens();
            assert!(
                opens.is_empty(),
                "{path} opened the daemon's database while a daemon runs and \
                 AH_DAEMON_DB_DIRECT_OPEN=refuse is set: {opens:?}"
            );
        }

        pub(crate) fn database(&self) -> &Path {
            &self.database
        }
    }

    impl Drop for RefusingDaemon {
        fn drop(&mut self) {
            // SAFETY: closing the descriptor this fixture opened; the env
            // restore runs under the same serial(env) guard as `start`.
            unsafe {
                libc::close(self.inotify);
                for (name, value) in &self.saved {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
    }
}
