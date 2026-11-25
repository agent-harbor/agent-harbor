// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a rollout's activation does with the user's isolated daemons
//! (`specs/Live-Upgrades.md` § Daemon replacement, "A rollout's activation
//! and isolated daemons").
//!
//! An isolated daemon is one a dev shell gave its own state: a subdirectory
//! of the user's state directory named by the worktree suffix
//! (`<worktree dir name>-<hash>`, `ah_domain_types::workspace`), holding its
//! `server.pid` and instance lock, with its database in the same-named
//! subdirectory of the data directory. One that runs an installed (`release`)
//! build other than the current one is stopped when it provably holds no
//! session, and reported, with its sessions, otherwise. It is not handed
//! over: a successor would need its state paths, which a release build no
//! longer derives from a dev shell. Every doubt leaves it running.

use std::path::{Path, PathBuf};

use ah_domain_types::BuildChannel;
use ah_server::current_build::{CurrentBuild, payload_identity_executable};
use ah_server::pidfile::{DaemonPidFile, daemon_instance_running, read_pid_file_opt};
// Separate and gated: `instance_lock_path` is used only by the
// `#[cfg(target_os = "linux")]` inode comparison below and by the
// `#[cfg(all(test, target_os = "linux"))]` tests, so on any other platform it
// is an unused import -- which `-D warnings` makes
// `error: could not compile ah-cli`, failing the workspace clippy hook and so
// blocking every commit from a non-Linux worktree. A `cfg` cannot be attached
// to one name inside a braced `use` list, hence the second statement.
#[cfg(target_os = "linux")]
use ah_server::pidfile::instance_lock_path;
use tracing::{info, warn};

/// Session statuses that hold nothing any more. `finished` is not among
/// them: a finished session still holds its resources until it is reclaimed
/// (`ah_rest_api_contract::SessionStatus`). Any other status is one a daemon
/// may still be serving, and keeps it running.
const ENDED_SESSION_STATUSES: &str =
    "'stopped', 'interrupted', 'completed', 'failed', 'cancelled', 'reclaimed'";

/// What the activation found, or did, for one isolated daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IsolatedDaemon {
    /// Sent SIGTERM: a release build other than the current one, provably
    /// holding no session.
    Stopped { dir: String, pid: u32 },
    /// Left running: it holds these sessions, or live child processes, or
    /// whether it holds any cannot be told (`reason`).
    Busy {
        dir: String,
        pid: u32,
        sessions: Vec<String>,
        children: usize,
        reason: Option<String>,
    },
    /// Left alone: not a release build of another version, or not provably
    /// the daemon its PID file names.
    LeftAlone {
        dir: String,
        pid: u32,
        reason: &'static str,
    },
}

/// Where the user's isolated daemons are.
pub(crate) struct IsolatedRoots {
    /// State directories whose subdirectories hold isolated daemons: the
    /// default (unsuffixed) state directory, and the primary's PID file
    /// directory when that is another one.
    pub state_dirs: Vec<PathBuf>,
    /// The default (unsuffixed) data directory, whose same-named
    /// subdirectories hold the isolated daemons' databases.
    pub data_dir: Option<PathBuf>,
}

impl IsolatedRoots {
    /// The roots for the user whose primary daemon's PID file is
    /// `primary_pid_file`.
    pub(crate) fn for_primary(primary_pid_file: &Path) -> Self {
        let mut state_dirs: Vec<PathBuf> = [
            ah_server::paths::default_pid_file_path().parent().map(Path::to_path_buf),
            primary_pid_file.parent().map(Path::to_path_buf),
        ]
        .into_iter()
        .flatten()
        .collect();
        state_dirs.dedup();
        Self {
            state_dirs,
            data_dir: ah_local_db::Database::default_daemon_path()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
        }
    }
}

/// Find the isolated daemons under `roots`, stop the idle ones of a release
/// build that is not `current`, and report the rest on standard error and in
/// the log. Nothing here fails the activation. `primary_pid_file` is never
/// touched.
pub(crate) fn retire_idle_isolated_daemons(
    roots: &IsolatedRoots,
    primary_pid_file: &Path,
    current: Option<&CurrentBuild>,
) -> Vec<IsolatedDaemon> {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let mut outcomes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for state_dir in &roots.state_dirs {
        let Ok(entries) = std::fs::read_dir(state_dir) else {
            continue;
        };
        let mut dirs: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        dirs.sort();
        for dir in dirs {
            let pid_file = state_dir.join(&dir).join("server.pid");
            if pid_file == primary_pid_file || !seen.insert(pid_file.clone()) {
                continue;
            }
            // Only a running daemon's directory: its instance lock is held.
            if !pid_file.is_file() || !daemon_instance_running(&pid_file) {
                continue;
            }
            let Ok(Some(record)) = read_pid_file_opt(&pid_file) else {
                continue;
            };
            let database =
                roots.data_dir.as_ref().map(|data| data.join(&dir).join("daemon.sqlite"));
            let outcome = decide(&dir, &pid_file, &record, current, database.as_deref());
            report(&host, &outcome);
            outcomes.push(outcome);
        }
    }
    outcomes
}

/// Log the outcome, and print the ones an operator acts on to standard error,
/// where the rest of a switch's output goes.
#[allow(clippy::disallowed_methods)] // The activation's own output (see `activate.rs`).
fn report(host: &str, outcome: &IsolatedDaemon) {
    match outcome {
        IsolatedDaemon::Stopped { dir, pid } => {
            info!(%dir, pid, "stopped an idle isolated daemon of an older build");
            eprintln!(
                "agent-harbor: isolated daemon {dir} (pid {pid}) on {host}: idle, older build; stopped"
            );
        }
        IsolatedDaemon::Busy {
            dir,
            pid,
            sessions,
            children,
            reason,
        } => {
            warn!(%dir, pid, ?sessions, children, ?reason, "an isolated daemon of an older build may still hold sessions; left running");
            let mut why = Vec::new();
            if !sessions.is_empty() {
                why.push(format!("sessions [{}]", sessions.join(", ")));
            }
            if *children > 0 {
                why.push(format!("{children} child process(es)"));
            }
            if let Some(reason) = reason {
                why.push(reason.clone());
            }
            eprintln!(
                "agent-harbor: isolated daemon {dir} (pid {pid}) on {host}: older build, left running: {}",
                why.join("; ")
            );
        }
        IsolatedDaemon::LeftAlone { dir, pid, reason } => {
            info!(%dir, pid, reason, "left an isolated daemon alone");
        }
    }
}

/// The decision for one isolated daemon, stopping it when that is the
/// decision.
fn decide(
    dir: &str,
    pid_file: &Path,
    record: &DaemonPidFile,
    current: Option<&CurrentBuild>,
    derived_database: Option<&Path>,
) -> IsolatedDaemon {
    let left_alone = |reason| IsolatedDaemon::LeftAlone {
        dir: dir.to_string(),
        pid: record.pid,
        reason,
    };
    let busy =
        |sessions: Vec<String>, children: usize, reason: Option<String>| IsolatedDaemon::Busy {
            dir: dir.to_string(),
            pid: record.pid,
            sessions,
            children,
            reason,
        };
    match record.build.as_ref().map(|build| build.channel) {
        Some(BuildChannel::Release) => {}
        Some(_) => return left_alone("a dev build's daemon"),
        None => return left_alone("its PID file names no build channel"),
    }
    if current.is_some_and(|current| {
        payload_identity_executable(&record.version)
            .is_some_and(|executable| current.contains(&executable))
    }) {
        return left_alone("it runs the current build");
    }
    // The PID file is written after the lock is taken, so it may still name
    // a previous daemon: only the lock's holder, owned by this user, is it.
    match lock_holder_is(pid_file, record.pid) {
        Some(true) => {}
        Some(false) => return left_alone("its PID file does not name its lock holder"),
        None => {
            return busy(
                Vec::new(),
                0,
                Some("its lock holder cannot be confirmed here".into()),
            );
        }
    }
    let Some(children) = super::displacement::live_children(record.pid) else {
        return busy(
            Vec::new(),
            0,
            Some("its child processes cannot be counted here".into()),
        );
    };
    let database = open_database(record.pid)
        .or_else(|| derived_database.map(Path::to_path_buf))
        .filter(|database| database.is_file());
    let sessions = match database.as_deref().map(live_sessions) {
        Some(Ok(sessions)) => sessions,
        Some(Err(error)) => {
            return busy(
                Vec::new(),
                children.len(),
                Some(format!("its database cannot be read: {error}")),
            );
        }
        None => {
            return busy(
                Vec::new(),
                children.len(),
                Some("its database is not found".into()),
            );
        }
    };
    if !sessions.is_empty() || !children.is_empty() {
        return busy(sessions, children.len(), None);
    }
    if !terminate(record.pid) {
        return busy(Vec::new(), 0, Some("SIGTERM could not be sent".into()));
    }
    IsolatedDaemon::Stopped {
        dir: dir.to_string(),
        pid: record.pid,
    }
}

/// Whether `pid` holds the instance lock of `pid_file` and runs as this user,
/// from `/proc/locks` and `/proc/<pid>`; `None` where that cannot be read.
fn lock_holder_is(pid_file: &Path, pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let inode = std::fs::metadata(instance_lock_path(pid_file)).ok()?.ino();
        let locks = std::fs::read_to_string("/proc/locks").ok()?;
        let holds = locks.lines().any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields.get(1) == Some(&"FLOCK")
                && fields.get(4).and_then(|holder| holder.parse::<u32>().ok()) == Some(pid)
                && fields
                    .get(5)
                    .and_then(|id| id.rsplit(':').next())
                    .is_some_and(|ino| ino.parse::<u64>().ok() == Some(inode))
        });
        // SAFETY: getuid(2) has no preconditions.
        let own_uid = unsafe { libc::getuid() };
        // The real uid from `/proc/<pid>/status`, not the owner of
        // `/proc/<pid>`: a non-dumpable process's entries are owned by root
        // (proc(5)), and a daemon that provisions approval surfaces is
        // non-dumpable (APR-AREQ6), so the owner would make it someone else's.
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let same_user = status_real_uid(&status) == Some(own_uid);
        Some(holds && same_user)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid_file, pid);
        None
    }
}

/// The real uid on the `Uid:` line of a `/proc/<pid>/status` text (real,
/// effective, saved, filesystem; proc_pid_status(5)).
#[cfg(target_os = "linux")]
fn status_real_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_whitespace().next())
        .and_then(|uid| uid.parse().ok())
}

/// The `daemon.sqlite` file the daemon `pid` has open, from `/proc/<pid>/fd`;
/// `None` when it has none open or that cannot be read.
fn open_database(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .ok()?
            .flatten()
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .find(|target| target.file_name().is_some_and(|name| name == "daemon.sqlite"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// The ids of the sessions `database` lists in any status that is not
/// ended ([`ENDED_SESSION_STATUSES`]), through one read-only connection. A
/// file that is not there is an error: a running daemon has its database.
///
/// The file is another daemon's `daemon.sqlite`, so it is declared a daemon
/// database first: when it is encrypted, the connection is keyed with that
/// daemon's key, which this process loads (SDS3, item 10 of
/// `specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key";
/// on Linux its own `daemon-db.key` beside it).
fn live_sessions(database: &Path) -> anyhow::Result<Vec<String>> {
    if !database.is_file() {
        anyhow::bail!("{} does not exist", database.display());
    }
    ah_local_db::daemon_db_key::declare_daemon_database(database);
    let path = database.to_path_buf();
    // A runtime of its own on its own thread: the activation is synchronous
    // and may itself run inside a runtime.
    std::thread::scope(|scope| {
        scope
            .spawn(move || -> anyhow::Result<Vec<String>> {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                runtime.block_on(async move {
                    use sqlx::ConnectOptions as _;
                    let options = sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&path)
                        .read_only(true)
                        .busy_timeout(std::time::Duration::from_secs(2));
                    let mut connection =
                        ah_local_db::daemon_db_key::keyed_sqlite_connect_options(&path, options)
                            .await?
                            .connect()
                            .await?;
                    let ids: Vec<String> = sqlx::query_scalar(&format!(
                        "SELECT id FROM sessions WHERE status NOT IN ({ENDED_SESSION_STATUSES}) ORDER BY id"
                    ))
                    .fetch_all(&mut connection)
                    .await?;
                    Ok(ids)
                })
            })
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the reader panicked")))
    })
}

/// SIGTERM `pid`, the daemon's ordinary shutdown; whether it was sent.
fn terminate(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: kill(2) with a positive pid and a valid signal number.
        unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Child, Command};
    use std::time::Duration;

    /// The owner check reads the real uid, which a non-dumpable process (owned
    /// by root in `/proc`) still reports as its user's.
    #[test]
    fn the_real_uid_is_read_from_the_status_text() {
        let status = "Name:\tah\nUmask:\t0022\nUid:\t1000\t1001\t1002\t1003\nGid:\t100\n";
        assert_eq!(status_real_uid(status), Some(1000));
        assert_eq!(status_real_uid("Name:\tah\n"), None);
        let own = std::fs::read_to_string("/proc/self/status").unwrap();
        // SAFETY: getuid(2) has no preconditions.
        assert_eq!(status_real_uid(&own), Some(unsafe { libc::getuid() }));
    }

    /// A stand-in isolated daemon: a process holding the instance lock of
    /// `<state>/<dir>/server.pid` itself, with a PID file
    /// naming it and the given build channel. The build channel is fixed at
    /// compile time, so a test cannot run a real release-build daemon; the
    /// decision reads only the lock, the PID file, the database and the
    /// process's children. It leads a process group, killed when dropped.
    struct StandIn {
        child: Child,
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
                // SAFETY: killpg(2) on the stand-in's own process group.
                unsafe {
                    libc::killpg(group, libc::SIGKILL);
                }
            }
            let _ = self.child.wait();
        }
    }

    const OLD_BUILD: &str = "0.6.16|bin:/nix/store/old-agent-harbor/bin/ah:1:2:3:4:5";

    fn stand_in(state: &Path, dir: &str, channel: &str, with_child: bool) -> StandIn {
        stand_in_with(state, dir, channel, with_child, OLD_BUILD, None)
    }

    /// `pid_override`: the pid the PID file names instead of the holder's.
    fn stand_in_with(
        state: &Path,
        dir: &str,
        channel: &str,
        with_child: bool,
        version: &str,
        pid_override: Option<u32>,
    ) -> StandIn {
        let daemon_dir = state.join(dir);
        std::fs::create_dir_all(&daemon_dir).unwrap();
        let pid_file = daemon_dir.join("server.pid");
        let lock = instance_lock_path(&pid_file);
        // This test binary, re-run as the lock-holding helper below: the
        // process that takes the lock is the one the PID file names, as a
        // daemon is (a shell's `flock` would take it in a child of its own).
        let child = Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "daemon::isolated::tests::helper_hold_the_instance_lock",
                "--ignored",
                "--nocapture",
            ])
            .env(STAND_IN_LOCK_ENV, &lock)
            .env(STAND_IN_CHILD_ENV, if with_child { "1" } else { "0" })
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let named = pid_override.unwrap_or(child.id());
        std::fs::write(
            &pid_file,
            format!(
                r#"{{"pid":{named},"version":"{version}","started_at":"2026-11-05T00:00:00Z","control_sock":"/nonexistent","channel":"{channel}"}}"#
            ),
        )
        .unwrap();
        for _ in 0..100 {
            let locked = daemon_instance_running(&pid_file);
            let ready = !with_child
                || super::super::displacement::live_children(child.id())
                    .is_some_and(|children| !children.is_empty());
            if locked && ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        StandIn { child }
    }

    /// The lock file the helper holds; set only by a test that spawns it.
    const STAND_IN_LOCK_ENV: &str = "AH_TEST_ISOLATED_STAND_IN_LOCK";
    /// `1`: the helper also runs a child process.
    const STAND_IN_CHILD_ENV: &str = "AH_TEST_ISOLATED_STAND_IN_CHILD";

    /// Helper process of the stand-ins: take the instance lock at
    /// [`STAND_IN_LOCK_ENV`], start a `sleep` child when asked, and wait to
    /// be killed. Inert unless spawned by a test.
    #[test]
    #[ignore = "helper process of the isolated-daemon stand-ins"]
    fn helper_hold_the_instance_lock() {
        let Some(lock) = std::env::var_os(STAND_IN_LOCK_ENV) else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock)
            .unwrap();
        fs2::FileExt::lock_exclusive(&file).unwrap();
        let _child = (std::env::var(STAND_IN_CHILD_ENV).as_deref() == Ok("1"))
            .then(|| Command::new("sleep").arg("600").spawn().unwrap());
        std::thread::sleep(Duration::from_secs(600));
    }

    fn exited_within(stand_in: &mut StandIn, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if matches!(stand_in.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// A database whose `sessions` table holds `rows` (`(id, status)`).
    fn database_with(path: &Path, rows: &[(&str, &str)]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let path = path.to_path_buf();
        let rows: Vec<(String, String)> =
            rows.iter().map(|(id, status)| (id.to_string(), status.to_string())).collect();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                use sqlx::ConnectOptions as _;
                let mut connection = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true)
                    .connect()
                    .await
                    .unwrap();
                sqlx::query("CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT NOT NULL)")
                    .execute(&mut connection)
                    .await
                    .unwrap();
                for (id, status) in rows {
                    sqlx::query("INSERT INTO sessions VALUES (?, ?)")
                        .bind(id)
                        .bind(status)
                        .execute(&mut connection)
                        .await
                        .unwrap();
                }
            });
    }

    /// A temporary state and data root with no primary daemon in it.
    struct Roots {
        dir: tempfile::TempDir,
        roots: IsolatedRoots,
        data: PathBuf,
        primary: PathBuf,
    }

    fn roots() -> Roots {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&state).unwrap();
        Roots {
            primary: state.join("server.pid"),
            roots: IsolatedRoots {
                state_dirs: vec![state],
                data_dir: Some(data.clone()),
            },
            data,
            dir,
        }
    }

    fn run(roots: &Roots) -> Vec<IsolatedDaemon> {
        retire_idle_isolated_daemons(&roots.roots, &roots.primary, None)
    }

    #[test]
    fn an_idle_release_daemon_of_an_older_build_is_stopped() {
        let r = roots();
        // Not an `agent-harbor-` prefix: suffixes name the worktree directory.
        database_with(
            &r.data.join("release-management-583df8bb/daemon.sqlite"),
            &[("ended", "stopped"), ("done", "completed")],
        );
        let mut idle = stand_in(
            &r.roots.state_dirs[0],
            "release-management-583df8bb",
            "release",
            false,
        );
        let outcomes = run(&r);
        assert!(
            matches!(outcomes.as_slice(), [IsolatedDaemon::Stopped { dir, .. }] if dir == "release-management-583df8bb"),
            "{outcomes:?}"
        );
        assert!(
            exited_within(&mut idle, Duration::from_secs(5)),
            "the idle daemon was not stopped"
        );
    }

    #[test]
    fn a_release_daemon_that_holds_sessions_is_left_running_and_reported() {
        let r = roots();
        database_with(
            &r.data.join("busy-00000001/daemon.sqlite"),
            &[
                ("s1", "running"),
                ("s2", "paused"),
                ("s3", "finished"),
                ("old", "stopped"),
            ],
        );
        database_with(&r.data.join("parent-00000002/daemon.sqlite"), &[]);
        let mut busy = stand_in(&r.roots.state_dirs[0], "busy-00000001", "release", false);
        let mut parent = stand_in(&r.roots.state_dirs[0], "parent-00000002", "release", true);
        let outcomes = run(&r);
        assert!(
            outcomes.iter().any(|outcome| matches!(outcome,
                IsolatedDaemon::Busy { dir, sessions, .. }
                    if dir == "busy-00000001"
                        && sessions == &["s1".to_string(), "s2".to_string(), "s3".to_string()])),
            "{outcomes:?}"
        );
        assert!(
            outcomes.iter().any(|outcome| matches!(outcome,
                IsolatedDaemon::Busy { dir, children, .. } if dir == "parent-00000002" && *children > 0)),
            "{outcomes:?}"
        );
        assert!(
            !exited_within(&mut busy, Duration::from_secs(1)),
            "a daemon holding sessions was stopped"
        );
        assert!(
            !exited_within(&mut parent, Duration::from_secs(1)),
            "a daemon with a child was stopped"
        );
    }

    /// A database that cannot be found does not read as "no sessions".
    #[test]
    fn a_daemon_whose_database_is_not_found_is_left_running() {
        let r = roots();
        let mut lost = stand_in(&r.roots.state_dirs[0], "lost-00000003", "release", false);
        let outcomes = run(&r);
        assert!(
            matches!(outcomes.as_slice(), [IsolatedDaemon::Busy { reason: Some(reason), .. }] if reason.contains("not found")),
            "{outcomes:?}"
        );
        assert!(
            !exited_within(&mut lost, Duration::from_secs(1)),
            "a daemon with no database found was stopped"
        );
    }

    #[test]
    fn a_dev_build_or_current_build_daemon_is_left_alone() {
        let r = roots();
        let mut dev = stand_in(&r.roots.state_dirs[0], "dev-00000004", "dev", false);
        let current_root = r.dir.path().join("current");
        std::fs::create_dir_all(current_root.join("bin")).unwrap();
        std::fs::write(current_root.join("bin/ah"), b"").unwrap();
        let current_version = format!(
            "0.6.16|bin:{}:1:2:3:4:5",
            current_root.canonicalize().unwrap().join("bin/ah").display()
        );
        let mut current = stand_in_with(
            &r.roots.state_dirs[0],
            "current-00000005",
            "release",
            false,
            &current_version,
            None,
        );
        let build = CurrentBuild::from_root(&current_root).unwrap();
        let outcomes = retire_idle_isolated_daemons(&r.roots, &r.primary, Some(&build));
        assert!(
            outcomes.iter().any(|outcome| matches!(outcome,
                IsolatedDaemon::LeftAlone { dir, reason, .. } if dir == "dev-00000004" && *reason == "a dev build's daemon")),
            "{outcomes:?}"
        );
        assert!(
            outcomes.iter().any(|outcome| matches!(outcome,
                IsolatedDaemon::LeftAlone { dir, reason, .. } if dir == "current-00000005" && *reason == "it runs the current build")),
            "{outcomes:?}"
        );
        assert!(!exited_within(&mut dev, Duration::from_secs(1)));
        assert!(!exited_within(&mut current, Duration::from_secs(1)));
    }

    /// A PID file naming another pid than the lock holder (a stale file a
    /// starting daemon has not rewritten yet) is not trusted: nothing is
    /// signalled.
    #[test]
    fn a_pid_file_that_does_not_name_the_lock_holder_is_left_alone() {
        let r = roots();
        database_with(&r.data.join("stale-00000006/daemon.sqlite"), &[]);
        let mut bystander = Command::new("sleep").arg("600").process_group(0).spawn().unwrap();
        let mut holder = stand_in_with(
            &r.roots.state_dirs[0],
            "stale-00000006",
            "release",
            false,
            OLD_BUILD,
            Some(bystander.id()),
        );
        let outcomes = run(&r);
        let bystander_alive = matches!(bystander.try_wait(), Ok(None));
        let _ = bystander.kill();
        let _ = bystander.wait();
        assert!(
            matches!(outcomes.as_slice(), [IsolatedDaemon::LeftAlone { reason, .. }] if reason.contains("lock holder")),
            "{outcomes:?}"
        );
        assert!(
            bystander_alive,
            "the process the stale PID file named was signalled"
        );
        assert!(!exited_within(&mut holder, Duration::from_secs(1)));
    }
}
