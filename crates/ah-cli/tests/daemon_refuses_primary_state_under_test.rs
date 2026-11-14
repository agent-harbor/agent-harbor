// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon under the test harness refuses to start on the user's own
//! daemon's state directory or log (`specs/Auto-Daemonization.md`
//! § "Test-run binding", `ah_server::primary_state_guard`).
//!
//! The defect (`issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`):
//! nothing stopped a test's daemon from resolving the per-user default state
//! directory or being handed the default `--log-file`, which are the user's
//! own daemon's; on one macOS host a worktree's daemon wrote the primary's
//! `~/Library/Logs/daemon.log` for twelve days.
//!
//! Each case runs the real `ah server start --no-access-point-loop` with the
//! harness marker and a fake per-user root as `HOME`, so "the user's own
//! state and log" are directories of the case, never the real ones:
//!
//! - `AH_HOME` is the fake user's primary state directory: refused, naming
//!   the path and the rule, and no database is created there;
//! - `--log-file` is the fake user's primary `daemon.log`: refused, and the
//!   file is not created;
//! - the control, an isolated `AH_HOME` and log: the daemon starts.
//!
//! # Mocks
//!
//! None: the daemon is the real `ah`. Only `HOME` is a stand-in for the
//! user's.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use private_daemon::PrivateDaemon;

/// How long a refusal may take: it comes before the log and the database
/// are opened, after the configuration is loaded.
const REFUSED_WITHIN: Duration = Duration::from_secs(60);
/// How long the control daemon may take to write its PID file (a cold start
/// runs the database migrations; on a loaded shared host that takes a while).
const READY_WITHIN: Duration = Duration::from_secs(150);

const RULE: &str = "refusing to start the daemon under the test harness";

struct Case {
    /// Dropped before `root`: its `Drop` stops a daemon this case left.
    daemon: PrivateDaemon,
    /// Short, under /tmp: the control socket path must fit `SUN_LEN`.
    root: tempfile::TempDir,
    log: PathBuf,
}

impl Case {
    fn new(name: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("ah-prs-")
            .tempdir_in("/tmp")
            .expect("create the case root");
        let home = root.path().join("n");
        std::fs::create_dir_all(&home).expect("create the isolated home");
        let log = std::env::temp_dir().join(format!(
            "daemon-refuses-primary-state-{name}-{}.log",
            std::process::id()
        ));
        let _ = std::fs::write(
            &log,
            format!("case {name}\nroot {}\n", root.path().display()),
        );
        Self {
            daemon: PrivateDaemon::new(&home),
            root,
            log,
        }
    }

    /// The fake user's home.
    fn user_home(&self) -> PathBuf {
        self.root.path().join("u")
    }

    /// The fake user's own state directory, as the product resolves it.
    fn primary_state(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.user_home().join("Library/Application Support/agent-harbor")
        } else {
            self.user_home().join(".local/state/agent-harbor")
        }
    }

    /// The fake user's own daemon log.
    fn primary_log(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.user_home().join("Library/Logs/daemon.log")
        } else {
            self.user_home().join(".local/share/agent-harbor/daemon.log")
        }
    }

    fn note(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.log) {
            let _ = writeln!(file, "{}", line.as_ref());
        }
    }

    fn evidence(&self) -> String {
        for path in [self.root.path().join("out.log"), self.daemon.log_file()] {
            self.note(format!(
                "--- {} ---\n{}",
                path.display(),
                std::fs::read_to_string(&path).unwrap_or_default()
            ));
        }
        let size = std::fs::metadata(&self.log).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.log.display())
    }

    /// `ah [--log-file <log>] server start --no-access-point-loop` under the
    /// harness, in the isolated namespace, with the fake user's `HOME`.
    fn command(&self, log_file: Option<&Path>) -> Command {
        let user = self.user_home();
        std::fs::create_dir_all(&user).expect("create the fake user home");
        let runtime = self.daemon.home().join("r");
        std::fs::create_dir_all(&runtime).expect("create the runtime dir");
        let out = std::fs::File::create(self.root.path().join("out.log")).expect("output log");
        let mut command = Command::new(private_daemon::ah_binary());
        self.daemon.configure(&mut command);
        if let Some(log_file) = log_file {
            command.arg("--log-file").arg(log_file).env_remove("AH_LOG_FILE");
        }
        command
            .args(["server", "start", "--no-access-point-loop"])
            .env("AH_TEST_HARNESS", "1")
            .env("HOME", &user)
            .env("XDG_CONFIG_HOME", user.join(".config"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .stdout(out.try_clone().expect("clone the output log"))
            .stderr(out);
        command
    }

    /// Run `command` until it exits, or until [`REFUSED_WITHIN`] passes or
    /// `started` holds (then it is killed); its exit status, if it exited.
    fn run_expecting_refusal(
        &self,
        mut command: Command,
        started: impl Fn() -> bool,
    ) -> Option<std::process::ExitStatus> {
        let mut child: Child = command.spawn().expect("spawn ah server start");
        let deadline = Instant::now() + REFUSED_WITHIN;
        loop {
            if let Some(status) = child.try_wait().expect("poll the daemon") {
                self.note(format!("exited {status}"));
                return Some(status);
            }
            if started() || Instant::now() >= deadline {
                self.note("still running: the daemon was not refused");
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn output(&self) -> String {
        std::fs::read_to_string(self.root.path().join("out.log")).unwrap_or_default()
    }
}

#[test]
fn a_test_daemon_on_the_primary_state_dir_is_refused() {
    let case = Case::new("state");
    let primary = case.primary_state();
    let mut command = case.command(None);
    command
        .env("AH_HOME", &primary)
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_DAEMON_PID_FILE");
    let started = || primary.join("daemon.sqlite").exists() || primary.join("server.pid").exists();
    let status = case.run_expecting_refusal(command, started);
    let output = case.output();
    assert!(
        status.is_some_and(|status| !status.success()),
        "a daemon whose AH_HOME is the user's own state directory must refuse to start \
         ({status:?}); {}",
        case.evidence()
    );
    assert!(
        output.contains(RULE) && output.contains(&primary.display().to_string()),
        "the refusal must name the rule and the path; {}",
        case.evidence()
    );
    for file in ["daemon.sqlite", "state.db", "server.pid"] {
        assert!(
            !primary.join(file).exists(),
            "no {file} may be created in the user's own state directory; {}",
            case.evidence()
        );
    }
}

#[test]
fn a_test_daemon_on_the_primary_log_is_refused() {
    let case = Case::new("log");
    let primary_log = case.primary_log();
    let pid_file = case.daemon.pid_file();
    let started = || pid_file.exists();
    let status = case.run_expecting_refusal(case.command(Some(&primary_log)), started);
    let output = case.output();
    assert!(
        status.is_some_and(|status| !status.success()),
        "a daemon whose log is the user's own daemon.log must refuse to start ({status:?}); {}",
        case.evidence()
    );
    assert!(
        output.contains(RULE) && output.contains(&primary_log.display().to_string()),
        "the refusal must name the rule and the path; {}",
        case.evidence()
    );
    assert!(
        !primary_log.exists(),
        "the user's own daemon.log must not be created; {}",
        case.evidence()
    );
    assert!(
        !case.daemon.home().join("daemon.sqlite").exists(),
        "the refusal comes before the database is opened; {}",
        case.evidence()
    );
}

/// The control: the same daemon on an isolated home and log starts.
#[test]
fn a_test_daemon_on_an_isolated_home_and_log_starts() {
    let case = Case::new("control");
    let log_file = case.daemon.log_file();
    let mut child = case.command(Some(&log_file)).spawn().expect("spawn ah server start");
    let deadline = Instant::now() + READY_WITHIN;
    let ready = loop {
        if case.daemon.pid_file().exists() {
            break true;
        }
        if let Some(status) = child.try_wait().expect("poll the daemon") {
            case.note(format!("exited {status}"));
            break false;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    case.daemon.stop();
    let _ = child.kill();
    let _ = child.wait();
    let output = case.output();
    assert!(
        ready,
        "a daemon on an isolated home must start; {}",
        case.evidence()
    );
    assert!(!output.contains(RULE), "{}", case.evidence());
    assert!(
        !case.primary_log().exists() && !case.primary_state().exists(),
        "the control touches nothing of the user's; {}",
        case.evidence()
    );
}
