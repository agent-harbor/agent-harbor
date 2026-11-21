// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local daemon an integration test's `ah` launches cause, owned by that
//! test.
//!
//! Test support shared by the test crates that run real `ah` launches
//! (`tests/e2e-tests/launcher-commands`, which re-exports it as
//! `launcher_commands_e2e::private_daemon`, `ah-command-trace-e2e-tests`, and
//! `ah-cli`'s integration tests for [`no_managed_config`]).
//! It is a crate of its own so that neither test crate depends on the other.
//! `crates/ah-cli/tests/common/private_daemon.rs` is a different shape, kept
//! there: it owns a whole daemon namespace for `ah-cli`'s workflow tests
//! (endpoint aliases removed, provider calls confined to loopback) and adds an
//! owner watchdog that stops the daemon when the test process is killed;
//! here only `Drop` stops it. Every harness that runs `ah` shares
//! [`no_managed_config`], `ah-cli`'s included.
//!
//! A recorded `ah <agent> --non-interactive` launch registers its session with
//! the local daemon and starts one when none answers
//! (`crate::rest_cli::ensure_local_daemon_started` in `ah-cli`). The daemon it
//! spawns (`ah --log-file <log> daemon serve --daemon-child …`) has no idle timeout, so it
//! outlives the launch, and without isolation it shares the caller's pid file,
//! sockets and database, and logs to the caller's `daemon.log`.
//!
//! A test that runs such a launch therefore:
//!
//! 1. runs it with [`private_daemon_env`] (applied with [`apply_env`]), so the
//!    daemon's `HOME`, `AH_HOME` (and with it `daemon.log`), database, pid
//!    file and sockets all lie under the test's temporary directory;
//! 2. holds a [`PrivateDaemonStop`] from before the launch, which stops that
//!    daemon when it is dropped, pass or fail;
//! 3. where the test is about the launch itself, calls
//!    [`PrivateDaemonStop::stop_and_verify`] once the launch has returned, which
//!    stops the daemon and fails if it is still alive or wrote the caller's real
//!    log directory.
//!
//! `ah` has no `daemon stop` command (`ah daemon --help`), so the daemon is
//! stopped by the pid it published in the test's own pid file. That pid is
//! signalled only while the process holds the entry `AH_HOME=<the test's
//! AH_HOME>` in its environment (the auto-daemonization spawner passes the
//! caller's environment on) or names that directory on its command line, so a
//! pid the operating system has since reused for an unrelated process is never
//! signalled. Nothing here selects a process by name or pattern.
//!
//! A daemon writes its pid file only once it has bound its sockets, so a test
//! that ends while its daemon is still starting (a launch signalled before the
//! agent spawns) would find no pid to stop. The daemon takes its instance lock
//! (`server.pid.instance-lock`, `ah_server::pidfile::acquire_instance_lock`)
//! and the client that starts it the spawn lock (`server.pid.lock`) before
//! that, so while either is held and no live pid is published, the stop waits
//! for the pid file ([`PUBLISH_GRACE`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ah_process_output::ReliableOutput;

/// The `ps` to run: the system's on macOS, whose `-E` a `procps` `ps` from a
/// Nix dev shell does not have.
#[cfg(unix)]
const PS: &str = if cfg!(target_os = "macos") {
    "/bin/ps"
} else {
    "ps"
};

/// How long a daemon has to exit after `SIGTERM` before it is killed (Unix:
/// Windows has no graceful signal to send first).
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(10);

/// How long a killed daemon has to disappear.
const KILL_GRACE: Duration = Duration::from_secs(5);

/// How long a daemon that is still starting (its instance lock or the
/// spawning client's lock is held) has to publish its pid. A debug build's
/// cold start on a loaded host takes most of a minute.
const PUBLISH_GRACE: Duration = Duration::from_secs(60);

/// An environment change for one child process: `Some` sets the variable,
/// `None` removes it.
pub type EnvChange = (&'static str, Option<PathBuf>);

/// The environment that gives a launch its own local daemon: `HOME`, and
/// `AH_HOME` (the daemon's `daemon.log` lands in it, never in the caller's
/// `~/Library/Logs`), database, pid file and sockets under `root`, and no
/// ambient log override, REST target, agent shell or managed configuration
/// (see [`no_managed_config`]).
///
/// `ah_home` is normally a directory under `root`. The directories are not
/// created here; `ah` creates the ones it writes.
pub fn private_daemon_env(root: &Path, ah_home: &Path) -> Vec<EnvChange> {
    vec![
        ("HOME", Some(root.join("home"))),
        ("AH_HOME", Some(ah_home.to_path_buf())),
        ("AH_DAEMON_DB_PATH", Some(ah_home.join("daemon.sqlite"))),
        ("AH_DAEMON_PID_FILE", Some(pid_file(ah_home))),
        ("AH_DAEMON_CONTROL_SOCK", Some(ah_home.join("control.sock"))),
        ("AH_SOCKET_DIR", Some(root.join("sockets"))),
        ("AH_DETACHED_RUNS_DIR", Some(root.join("detached-runs"))),
        no_managed_config(ah_home),
        ("AH_LOG_FILE", None),
        ("AH_INSTANCE_NAME", None),
        ("AH_DETACH_AGENTS", None),
        ("IN_AGENT_SHELL", None),
        ("AH_API_BASE_URL", None),
        ("AH_REMOTE_SERVER", None),
        ("AH_REST_BASE_URL", None),
    ]
}

/// The variable naming the managed configuration file
/// (`config_core::paths::MANAGED_CONFIG_ENV`, spelled out here so that test
/// support does not link the configuration crate).
pub const MANAGED_CONFIG_ENV: &str = "AH_MANAGED_CONFIG";

/// The change that keeps the host's **managed** configuration away from an
/// `ah` a test runs: [`MANAGED_CONFIG_ENV`] naming a file under `ah_home`
/// that does not exist and that nothing creates.
///
/// The managed layer (`specs/Configuration.md` § "The managed layer") is not
/// under `HOME`, so isolating `HOME` and `AH_HOME` does not isolate it: by
/// default it is the per-account file beside the system file
/// (`/etc/agent-harbor/users/<account>.toml`), which a host's deployment
/// (NixOS, Home Manager) writes. A host whose file declares a server to
/// enroll in would have every `ah` of the test, its daemon included, dial
/// that real server, and a test's result would depend on the host's
/// configuration (seen on a Linux test host, 2026-11-18, where
/// `launcher_muse_basic_scenario` caught its daemon dialling the host's
/// server).
///
/// A named file replaces the per-account default, and a named file that is
/// absent is no layer and no error
/// (`config_core::paths::managed_config_path_with_source`), so the file must
/// not exist: whatever it held would be loaded as the managed layer. `ah`
/// never writes it. The path is absolute because a relative value is
/// rejected with a warning. A test that wants a managed layer names its own
/// file instead, setting [`MANAGED_CONFIG_ENV`] after this.
pub fn no_managed_config(ah_home: &Path) -> EnvChange {
    (MANAGED_CONFIG_ENV, Some(absent_managed_config(ah_home)))
}

/// The file [`no_managed_config`] points [`MANAGED_CONFIG_ENV`] at, for a
/// harness that sets the variable itself (a shell prelude, a
/// `std::env::set_var` guard, a builder chain).
pub fn absent_managed_config(ah_home: &Path) -> PathBuf {
    ah_home.join("no-managed-config.toml")
}

/// Apply `changes` to `command`. A `tokio::process::Command` is reached through
/// its `as_std_mut()`.
pub fn apply_env(command: &mut std::process::Command, changes: &[EnvChange]) {
    for (name, value) in changes {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
}

/// The pid file the daemon of `ah_home` publishes (`AH_DAEMON_PID_FILE` in
/// [`private_daemon_env`]; also where `ah` puts it when only `AH_HOME` is set).
pub fn pid_file(ah_home: &Path) -> PathBuf {
    ah_home.join("server.pid")
}

/// What a daemon published about itself in its pid file
/// (`ah_server::pidfile::DaemonPidFile`).
#[derive(Debug, Clone)]
pub struct PublishedDaemon {
    /// The daemon's process id.
    pub pid: u32,
    /// The file it logs to, when it published one.
    pub log_file: Option<PathBuf>,
}

/// The daemon `ah_home`'s pid file names, if the file exists and parses.
pub fn published_daemon(ah_home: &Path) -> Option<PublishedDaemon> {
    let text = std::fs::read_to_string(pid_file(ah_home)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok().filter(|pid| *pid > 1)?;
    let log_file = value.get("log_file").and_then(|v| v.as_str()).map(PathBuf::from);
    Some(PublishedDaemon { pid, log_file })
}

/// Whether some process holds a `flock(2)` lock on `path` that excludes a
/// shared one; `None` when the file cannot be opened (nobody ever took that
/// lock) or the platform offers no such probe.
///
/// `ah_server::pidfile::daemon_instance_running` and the spawn lock of
/// `ah_server::client` probe the same way (`fs2`, which is `flock` on Unix).
/// The probe holds a shared lock for an instant; the daemon's own acquisition
/// retries on contention, so it cannot be turned away by it.
fn lock_is_held(path: &Path) -> Option<bool> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(path).ok()?;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is open for the duration of both calls (`file` lives
        // until the end of this block); `flock` touches no memory.
        if unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) } == 0 {
            // SAFETY: as above.
            unsafe { libc::flock(fd, libc::LOCK_UN) };
            return Some(false);
        }
        let error = std::io::Error::last_os_error();
        Some(error.raw_os_error() == Some(libc::EWOULDBLOCK))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The live daemon `ah_home`'s pid file names, waiting up to [`PUBLISH_GRACE`]
/// for one that is still starting to publish itself (see the module
/// documentation). Returns at once when no daemon is running or starting.
pub fn await_published_daemon(ah_home: &Path) -> Option<PublishedDaemon> {
    let pid_file = pid_file(ah_home);
    let instance_lock = pid_file.with_extension("pid.instance-lock");
    let spawn_lock = pid_file.with_extension("pid.lock");
    let deadline = std::time::Instant::now() + PUBLISH_GRACE;
    loop {
        let published = published_daemon(ah_home);
        if let Some(daemon) = &published {
            if process_is_alive(daemon.pid) {
                return published;
            }
        }
        let starting =
            lock_is_held(&instance_lock) == Some(true) || lock_is_held(&spawn_lock) == Some(true);
        if !starting {
            return published;
        }
        if std::time::Instant::now() >= deadline {
            tracing::warn!(
                ah_home = %ah_home.display(),
                "a daemon is starting but published no live pid within {PUBLISH_GRACE:?}"
            );
            return published;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether process `pid` exists (a zombie counts as gone where that can be
/// told apart).
pub fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        use nix::errno::Errno;
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        match kill(Pid::from_raw(raw), None) {
            // EPERM: it exists but belongs to someone else.
            Ok(()) | Err(Errno::EPERM) => !is_zombie(pid),
            Err(_) => false,
        }
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .reliable_output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")))
            .unwrap_or(false)
    }
}

/// A daemon reparented to init after exit is reaped at once; a zombie only
/// remains while its parent (possibly this test) has not waited for it.
#[cfg(unix)]
fn is_zombie(pid: u32) -> bool {
    std::process::Command::new(PS)
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .reliable_output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim_start().starts_with('Z'))
        .unwrap_or(false)
}

/// The command line of `pid`, if it can be read.
#[cfg(unix)]
fn command_line(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(String::from_utf8_lossy(&raw).replace('\0', " "))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = std::process::Command::new(PS)
            .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
            .reliable_output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

/// The environment of `pid` as `ps -E` prints it: the command line followed by
/// the environment, space-separated and unquoted.
#[cfg(target_os = "macos")]
fn command_line_and_environment(pid: u32) -> Option<String> {
    let out = std::process::Command::new(PS)
        .args(["-E", "-ww", "-o", "command=", "-p", &pid.to_string()])
        .reliable_output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Whether `pid`'s environment holds the entry `wanted` (a whole `NAME=value`).
#[cfg(unix)]
fn environment_holds(pid: u32, wanted: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environ| {
            environ.split(|byte| *byte == 0).any(|entry| entry == wanted.as_bytes())
        })
    }
    #[cfg(target_os = "macos")]
    {
        command_line_and_environment(pid).is_some_and(|line| holds_environment_entry(&line, wanted))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (pid, wanted);
        false
    }
}

/// Whether `ps -E` output holds the entry `wanted`, which may itself contain
/// spaces: an occurrence preceded by a space and followed by whitespace or the
/// end, so `AH_HOME=/a/b` does not match `AH_HOME=/a/bc`. (The same rule as
/// `holds_environment_entry` in `crates/ah-cli/tests/common/private_daemon.rs`.)
#[cfg(any(target_os = "macos", test))]
fn holds_environment_entry(ps_output: &str, wanted: &str) -> bool {
    let line = ps_output.trim_end();
    line.match_indices(wanted).any(|(at, _)| {
        line[..at].ends_with(' ')
            && line[at + wanted.len()..].chars().next().is_none_or(char::is_whitespace)
    })
}

/// Whether `pid` is the daemon of `ah_home`: its environment holds
/// `AH_HOME=<ah_home>`, or its command line names `ah_home` (the auto-started
/// daemon's `--log-file <AH_HOME>/daemon.log`, an explicitly started one's
/// `--pid-file`). A process neither can be read for is not taken for it.
#[cfg(unix)]
fn is_daemon_of(pid: u32, ah_home: &Path) -> bool {
    let homes = spellings(ah_home);
    homes.iter().any(|home| environment_holds(pid, &format!("AH_HOME={home}")))
        || command_line(pid)
            .is_some_and(|line| homes.iter().any(|home| line.contains(home.as_str())))
}

/// The spellings of `path` a daemon's command line may carry: as given, and
/// with symlinks resolved (`/var` is `/private/var` on macOS).
fn spellings(path: &Path) -> Vec<String> {
    let mut all = vec![path.to_string_lossy().into_owned()];
    if let Ok(canonical) = path.canonicalize() {
        let canonical = canonical.to_string_lossy().into_owned();
        if !all.contains(&canonical) {
            all.push(canonical);
        }
    }
    all
}

/// Stop the daemon `ah_home`'s pid file names and wait for it to exit.
///
/// A daemon that is still starting is waited for ([`await_published_daemon`]).
/// Returns the pid it stopped, or `None` when no daemon was published or the
/// published pid is no longer a process of this `ah_home` (on Unix it must
/// pass [`is_daemon_of`]).
pub fn stop_private_daemon(ah_home: &Path) -> Option<u32> {
    let daemon = await_published_daemon(ah_home)?;
    let pid = daemon.pid;
    if !process_is_alive(pid) {
        return None;
    }
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let owned = || is_daemon_of(pid, ah_home);
        if !owned() {
            tracing::warn!(
                pid,
                ah_home = %ah_home.display(),
                "not stopping the published daemon: neither its environment nor its command \
                 line names its AH_HOME"
            );
            return None;
        }
        let target = Pid::from_raw(i32::try_from(pid).ok()?);
        let _ = kill(target, Signal::SIGTERM);
        // Checked again before the kill: a pid that has meanwhile been
        // reused is left alone.
        if !wait_for_exit(pid, STOP_GRACE) && owned() {
            let _ = kill(target, Signal::SIGKILL);
            wait_for_exit(pid, KILL_GRACE);
        }
    }
    #[cfg(windows)]
    {
        // `/PID` names exactly this process (and `/T` its children); there is
        // no graceful signal to send first.
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        wait_for_exit(pid, KILL_GRACE);
    }
    Some(pid)
}

/// Poll until `pid` is gone; `false` when it outlived `budget`.
fn wait_for_exit(pid: u32, budget: Duration) -> bool {
    let deadline = std::time::Instant::now() + budget;
    while process_is_alive(pid) {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// The files `pid` holds open, where the platform lets a test list them.
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    #[cfg(target_os = "linux")]
    {
        let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        Some(
            entries
                .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
                .collect(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/lsof")
            .args(["-n", "-P", "-Fn", "-p", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .reliable_output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        Some(
            text.lines()
                .filter_map(|line| line.strip_prefix('n'))
                .map(PathBuf::from)
                .collect(),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Whether any process holds `path` open; `None` when that cannot be told.
fn held_open_by_anyone(path: &Path) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        // Exit status 1 with no output: nobody holds it.
        let out = std::process::Command::new("/usr/sbin/lsof")
            .args(["-t", "--"])
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .reliable_output()
            .ok()?;
        Some(!out.stdout.iter().all(u8::is_ascii_whitespace))
    }
    #[cfg(target_os = "linux")]
    {
        let target = path.canonicalize().ok()?;
        let held = std::fs::read_dir("/proc").ok()?.filter_map(Result::ok).any(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .and_then(open_files)
                .is_some_and(|files| files.contains(&target))
        });
        Some(held)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        None
    }
}

/// The directory the caller's own Agent Harbor logs to, from this (test)
/// process's environment: `~/Library/Logs` on macOS,
/// `${XDG_DATA_HOME:-~/.local/share}/agent-harbor` on Linux.
pub fn real_log_dir() -> Option<PathBuf> {
    ah_logging::primary_log_dir_with(|key| std::env::var_os(key))
}

/// Size and modification time of a file, never its content.
type Stamp = Option<(u64, SystemTime)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// Stops the private daemon of one `AH_HOME` when dropped, so neither a
/// passing nor a failing test leaves an `ah server start` behind.
///
/// Create it before the launch that may start the daemon: it also records the
/// size and modification time of the caller's real `daemon.log`, for
/// [`Self::stop_and_verify`].
pub struct PrivateDaemonStop {
    ah_home: PathBuf,
    real_daemon_log: Option<(PathBuf, Stamp)>,
}

impl PrivateDaemonStop {
    /// Guard the daemon `ah_home` will hold.
    pub fn new(ah_home: &Path) -> Self {
        let real_daemon_log = real_log_dir().map(|dir| {
            let log = dir.join("daemon.log");
            let before = stamp(&log);
            (log, before)
        });
        Self {
            ah_home: ah_home.to_path_buf(),
            real_daemon_log,
        }
    }

    /// Stop the daemon now (see [`stop_private_daemon`]); `Drop` then has
    /// nothing left to do.
    pub fn stop(&mut self) -> Option<u32> {
        stop_private_daemon(&self.ah_home)
    }

    /// Stop the daemon and check that the test owned it completely: the
    /// daemon is dead afterwards, it logged inside `AH_HOME`, it held nothing
    /// open in the caller's real log directory, and the caller's real
    /// `daemon.log` did not change.
    ///
    /// The last check compares only size and modification time (the content is
    /// the operator's and is never read). It is skipped while another process
    /// (the operator's own daemon) holds that file or its `daemon.log.lock`
    /// open, because that daemon writes it at any time, and on a platform where
    /// open files cannot be listed (anything but Linux and macOS). On a
    /// developer machine with a running daemon it is therefore usually
    /// skipped; the published `log_file` and open-files checks still cover
    /// this test's daemon then, and the size/mtime check bites on a host
    /// without one (CI).
    ///
    /// Returns every violation found, one line each.
    pub fn stop_and_verify(&mut self) -> Result<(), String> {
        let mut problems = Vec::new();
        let real_dir = real_log_dir();
        // Waits for a daemon that is still starting, so the checks below see it.
        let published = await_published_daemon(&self.ah_home);

        if let Some(daemon) = &published {
            if let Some(log_file) = &daemon.log_file {
                if !spellings(&self.ah_home).iter().any(|home| log_file.starts_with(home)) {
                    problems.push(format!(
                        "daemon {} logs to {}, outside its AH_HOME {}",
                        daemon.pid,
                        log_file.display(),
                        self.ah_home.display()
                    ));
                }
            }
            if let (Some(real_dir), Some(files)) = (&real_dir, open_files(daemon.pid)) {
                let real = spellings(real_dir);
                for file in files {
                    if real.iter().any(|dir| file.starts_with(dir)) {
                        problems.push(format!(
                            "daemon {} holds {} open in the caller's real log directory",
                            daemon.pid,
                            file.display()
                        ));
                    }
                }
            }
        }

        self.stop();
        if let Some(daemon) = &published {
            if process_is_alive(daemon.pid) {
                problems.push(format!(
                    "daemon {} recorded in {} is still alive after the test stopped it",
                    daemon.pid,
                    pid_file(&self.ah_home).display()
                ));
            }
        }

        if let Some((log, before)) = &self.real_daemon_log {
            let after = stamp(log);
            let changed = match (before, &after) {
                (None, Some(_)) => true,
                (Some(before), Some(after)) => before != after,
                (_, None) => false,
            };
            // The operator's daemon holds its `daemon.log.lock` (the
            // rotating writer's lock) open for its whole life, but opens
            // `daemon.log` itself only to write, so either one being held
            // marks a live writer this test does not own.
            let lock = log.with_file_name("daemon.log.lock");
            let other_writer = [log.as_path(), lock.as_path()]
                .into_iter()
                .map(held_open_by_anyone)
                .try_fold(false, |held, this| Some(held || this?));
            if changed && other_writer == Some(false) {
                problems.push(format!(
                    "the caller's real {} changed during the test ({before:?} -> {after:?})",
                    log.display()
                ));
            }
        }

        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("\n"))
        }
    }
}

impl Drop for PrivateDaemonStop {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::holds_environment_entry;

    #[test]
    fn an_environment_entry_matches_only_whole() {
        let ps = "/x/ah server start --log-file /h/a/daemon.log HOME=/h AH_HOME=/h/a PATH=/bin\n";
        assert!(holds_environment_entry(ps, "AH_HOME=/h/a"));
        assert!(
            !holds_environment_entry(ps, "AH_HOME=/h"),
            "a prefix of the value"
        );
        assert!(
            !holds_environment_entry(ps, "HOME=/h/a"),
            "a suffix of the name"
        );
        assert!(holds_environment_entry(
            "ah AH_HOME=/with space/a",
            "AH_HOME=/with space/a"
        ));
        assert!(!holds_environment_entry("ah AH_HOME=/h/ab", "AH_HOME=/h/a"));
    }
}
