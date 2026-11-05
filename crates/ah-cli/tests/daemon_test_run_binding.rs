// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon that an `ah` command auto-starts under the test harness ends with
//! its test run, and with its test's home, by itself
//! (`specs/Auto-Daemonization.md` § "Test-run binding",
//! `crates/ah-cli/src/daemon/test_run_binding.rs`).
//!
//! The defect this guards against
//! (`issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`):
//! the auto-started daemon is detached (`setsid()`) and has no idle timeout,
//! so it outlived every test whose harness did not stop it, and every test run
//! that was killed. 133 of them, hours old, polled one host's ZFS until the
//! OOM killer took the user's session.
//!
//! Each case runs a stand-in for the test-suite wrapper: a `sh` process that,
//! like `scripts/run-test-suite.sh`, exports its own identity
//! (`AH_TEST_SUITE_OWNER_PID`, and its kernel start time as
//! `AH_TEST_SUITE_OWNER_START_TIME`), runs `ah credentials status` (which
//! finds no daemon and auto-starts one through the real on-demand spawner),
//! and then sleeps. Then:
//!
//! - `a_daemon_ends_when_its_test_run_owner_is_killed`: the owner is
//!   `SIGKILL`ed, which no code can intercept; the daemon is gone within
//!   [`DAEMON_GONE_WITHIN`].
//! - `a_daemon_ends_when_its_test_home_is_removed`: no owner identity; the
//!   test home (`AH_HOME`, which holds the PID file) is removed, as a test's
//!   `TempDir` is when it ends; the daemon is gone within the bound.
//! - `a_daemon_outside_the_harness_outlives_its_launcher_and_its_home`: the
//!   production control. No identity and no harness marker; the owner is
//!   killed and the home removed, and the daemon keeps running. The test then
//!   stops it.
//!
//! The test process itself stays alive throughout, so the `PrivateDaemon`
//! namespace's own watchdog (which watches the test process) does not act;
//! it only stops the daemon when the namespace is dropped.
//!
//! # Mocks
//!
//! The owner is a stand-in (`sh`) for the suite wrapper. The daemon, its
//! spawner and the command that auto-starts it are the real `ah`.

#![cfg(target_os = "linux")]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use private_daemon::PrivateDaemon;

/// How long the owner may take to have a running daemon (a cold start runs
/// the database migrations; on a loaded shared host that takes a while).
const READY_WITHIN: Duration = Duration::from_secs(150);
/// How long a bound daemon may outlive its owner or its home: the binding's
/// one-second poll plus the graceful shutdown (at most 15 s), with margin for
/// a loaded host. Its own hard exit is at 30 s.
const DAEMON_GONE_WITHIN: Duration = Duration::from_secs(45);
/// How long the production control waits before concluding the daemon stays:
/// many times the binding's one-second poll.
const STAYS_FOR: Duration = Duration::from_secs(8);

/// The owner: export the suite identity (when asked), auto-start the daemon,
/// say so, sleep. `exec` keeps the pid and the start time, so the identity
/// still names the sleeping process.
const OWNER_SCRIPT: &str = r#"
if [ "$BIND_OWNER" = 1 ]; then
  stat=$(cat /proc/$$/stat)
  rest=${stat##*) }
  set -- $rest
  AH_TEST_SUITE_OWNER_PID=$$
  AH_TEST_SUITE_OWNER_START_TIME=${20}
  export AH_TEST_SUITE_OWNER_PID AH_TEST_SUITE_OWNER_START_TIME
fi
"$AH" credentials status >"$CLI_LOG" 2>&1
echo "ah credentials status exited $?" >>"$CLI_LOG"
: >"$READY"
exec sleep 600
"#;

/// The suite identity and harness markers the test process inherits from the
/// real run; each case sets only those it is about.
const INHERITED_BINDING_ENV: &[&str] =
    &["AH_TEST_SUITE_OWNER_PID", "AH_TEST_SUITE_OWNER_START_TIME"];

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
            .prefix("ah-trb-")
            .tempdir_in("/tmp")
            .expect("create the case root");
        let home = root.path().join("n");
        std::fs::create_dir_all(&home).expect("create the test home");
        let log = std::env::temp_dir().join(format!(
            "daemon-test-run-binding-{name}-{}.log",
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

    fn note(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.log) {
            let _ = writeln!(file, "{}", line.as_ref());
        }
    }

    /// The log path and size, and the evidence copied into it, for a failure.
    fn evidence(&self) -> String {
        for path in [self.root.path().join("cli.log"), self.daemon.log_file()] {
            self.note(format!(
                "--- {} ---\n{}",
                path.display(),
                std::fs::read_to_string(&path).unwrap_or_default()
            ));
        }
        let size = std::fs::metadata(&self.log).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.log.display())
    }

    /// Start the owner. `bind_owner`: export the suite identity. `harness`:
    /// keep the test-harness markers; without them the daemon runs as a
    /// production daemon would.
    fn spawn_owner(&self, bind_owner: bool, harness: bool) -> Child {
        let home = self.daemon.home();
        let mut command = Command::new("sh");
        self.daemon.configure(&mut command);
        for dir in [
            "h",
            "xdg-config",
            "xdg-state",
            "xdg-data",
            "xdg-cache",
            "run",
        ] {
            std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
        }
        for key in INHERITED_BINDING_ENV {
            command.env_remove(key);
        }
        if harness {
            command.env("AH_TEST_HARNESS", "1");
        } else {
            command.env_remove("NEXTEST").env_remove("AH_TEST_HARNESS");
        }
        command
            .arg("-c")
            .arg(OWNER_SCRIPT)
            .env("BIND_OWNER", if bind_owner { "1" } else { "0" })
            .env("AH", private_daemon::ah_binary())
            .env("CLI_LOG", self.root.path().join("cli.log"))
            .env("READY", self.root.path().join("owner-ready"))
            .env("HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_STATE_HOME", home.join("xdg-state"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env("XDG_RUNTIME_DIR", home.join("run"))
            // Not what these cases are about, and both would read the host's
            // ZFS from the production-control daemon.
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the owner")
    }

    /// Wait until the owner's command has run and its daemon has written a
    /// PID file naming a running process; that daemon's pid.
    fn wait_for_daemon(&self, owner: &mut Child) -> u32 {
        let ready = self.root.path().join("owner-ready");
        let deadline = Instant::now() + READY_WITHIN;
        loop {
            if ready.exists() {
                if let Some(pid) = daemon_pid(&self.daemon.pid_file()).filter(|pid| running(*pid)) {
                    self.note(format!("daemon pid {pid}"));
                    return pid;
                }
            }
            if let Some(status) = owner.try_wait().expect("poll the owner") {
                panic!(
                    "the owner ended ({status}) before its daemon ran; {}",
                    self.evidence()
                );
            }
            if Instant::now() >= deadline {
                let _ = owner.kill();
                let _ = owner.wait();
                panic!("no daemon ran within {READY_WITHIN:?}; {}", self.evidence());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The daemon's pid, from its PID file (`ah_server::pidfile::DaemonPidFile`).
fn daemon_pid(pid_file: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(pid_file).ok()?;
    let record: serde_json::Value = serde_json::from_str(&raw).ok()?;
    record.get("pid")?.as_u64().and_then(|pid| u32::try_from(pid).ok())
}

/// Whether `pid` is a running process (a zombie is not).
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
    })
}

/// Wait up to `within` for `pid` to stop running; whether it did.
fn gone_within(pid: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while running(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    !running(pid)
}

/// Stop `pid` whatever state the case left it in: SIGTERM, then SIGKILL.
fn stop(pid: u32) {
    let signal = |sig: &str| {
        let _ = Command::new("kill")
            .args([sig, &pid.to_string()])
            .stderr(Stdio::null())
            .status();
    };
    if !running(pid) {
        return;
    }
    signal("-TERM");
    if !gone_within(pid, Duration::from_secs(20)) {
        signal("-KILL");
    }
}

fn kill_owner(owner: &mut Child) {
    owner.kill().expect("SIGKILL the owner");
    owner.wait().expect("reap the owner");
}

#[test]
fn a_daemon_ends_when_its_test_run_owner_is_killed() {
    let case = Case::new("owner");
    let mut owner = case.spawn_owner(true, true);
    let pid = case.wait_for_daemon(&mut owner);

    // Bound, but its owner is alive: it stays.
    std::thread::sleep(Duration::from_secs(3));
    let ran_with_owner = running(pid);

    kill_owner(&mut owner);
    let went = gone_within(pid, DAEMON_GONE_WITHIN);
    stop(pid);
    assert!(
        ran_with_owner,
        "the daemon {pid} must keep running while its owner lives; {}",
        case.evidence()
    );
    assert!(
        went,
        "the daemon {pid} still ran {DAEMON_GONE_WITHIN:?} after its test-run owner was \
         SIGKILLed; {}",
        case.evidence()
    );
}

#[test]
fn a_daemon_ends_when_its_test_home_is_removed() {
    let case = Case::new("home");
    let mut owner = case.spawn_owner(false, true);
    let pid = case.wait_for_daemon(&mut owner);

    std::thread::sleep(Duration::from_secs(3));
    let ran_with_home = running(pid);

    // What a test's `TempDir` does when the test ends. The daemon's log is in
    // the home; keep it for a failure first.
    let _ = case.evidence();
    std::fs::remove_dir_all(case.daemon.home()).expect("remove the test home");
    let went = gone_within(pid, DAEMON_GONE_WITHIN);
    stop(pid);
    kill_owner(&mut owner);
    assert!(
        ran_with_home,
        "the daemon {pid} must keep running while its home exists; {}",
        case.evidence()
    );
    assert!(
        went,
        "the daemon {pid} still ran {DAEMON_GONE_WITHIN:?} after its test home was removed; {}",
        case.evidence()
    );
}

/// Production: no suite identity, no harness marker. The daemon's lifetime is
/// its own, as before the binding existed.
#[test]
fn a_daemon_outside_the_harness_outlives_its_launcher_and_its_home() {
    let case = Case::new("production");
    let mut owner = case.spawn_owner(false, false);
    let pid = case.wait_for_daemon(&mut owner);

    kill_owner(&mut owner);
    let stayed_without_owner = !gone_within(pid, STAYS_FOR);
    let _ = case.evidence();
    let _ = std::fs::remove_dir_all(case.daemon.home());
    let stayed_without_home = !gone_within(pid, STAYS_FOR);
    stop(pid);
    assert!(
        stayed_without_owner,
        "a production daemon {pid} must outlive the command that started it; {}",
        case.evidence()
    );
    assert!(
        stayed_without_home,
        "a production daemon {pid} must not watch its home; {}",
        case.evidence()
    );
}
