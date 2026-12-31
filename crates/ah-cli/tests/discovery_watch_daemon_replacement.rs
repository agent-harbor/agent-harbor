// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon that is replaced while its recorders cannot watch for themselves
//! leaves none of them rescanning on a timer (`specs/AHR-Event-Fusion.md` §
//! "Discovery wakeups", "Fallback").
//!
//! A recorder subscribes to the daemon for the changes of its agent's native
//! session files. When the daemon goes, it watches for itself, and when it
//! cannot, it rescans on a timer. That timer used to last for the rest of the
//! recording: wrappers of idle agents used most of a core each for days, all
//! of it re-reading the sub-agent transcripts of other sessions.
//!
//! Nothing is mocked but the agent, a sleeping stand-in: the daemon, the
//! recorders and the replacement are real `ah` processes in a private
//! namespace. The second daemon serves another socket than the one the
//! recorders were handed, as a supervised launch's do. The recorders' own watches fail for a real reason: the user's
//! inotify watches are used up (`inotify_add_watch(2)`, `ENOSPC`), as they
//! are for a moment when the daemon that goes still holds its thousands while
//! its recorders ask for theirs. The limit is that of a user namespace of the
//! test's own (`user_namespaces(7)`), lowered while the daemon is replaced
//! and raised after it; the host's is never touched. The sandbox has no
//! network, so nothing here can reach a server. The recorders' cost is the
//! kernel's account (`/proc/<pid>/io`, `/proc/<pid>/stat`).
//!
//! @tag recorder
//! @tag integration

#![cfg(target_os = "linux")]
// The sandbox prints a mark its parent test reads.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_test_process_tree::ProcessTree;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const RECORDERS: usize = 12;
/// Sub-agent transcripts of other sessions in the shared home.
const OTHERS: usize = 300;
/// The window each recorder's cost is measured over.
const WINDOW: Duration = Duration::from_secs(10);
/// Reads a second an idle recorder may make, all of its threads together.
/// Measured at about 55 for one that watches; a rescan every 150 ms of the
/// transcripts here makes thousands.
const READS_PER_SECOND: u64 = 200;
/// The most CPU an idle recorder may use, as a fraction of one core.
const CPU_BUDGET: f64 = 0.10;
/// Every recorder must watch again this soon after it can, beyond twice the
/// time it could not: after the watch limit was met the attempts come 1, 3
/// and 7 minutes after it, each wait up to a fifth longer.
const RETURN_MARGIN: Duration = Duration::from_secs(60 + 60);
/// Set in the sandbox.
const SANDBOX_ENV: &str = "AH_TEST_WATCH_LIMIT_SANDBOX";
/// The sandbox's own limit (`user_namespaces(7)`).
const WATCH_LIMIT: &str = "/proc/sys/user/max_inotify_watches";

/// A private namespace: every path a daemon or a recorder resolves.
struct Namespace {
    root: tempfile::TempDir,
}

impl Namespace {
    fn new() -> Self {
        // Directly under /tmp: the sockets must fit `SUN_LEN`.
        let root = tempfile::Builder::new().prefix("dwdr").tempdir_in("/tmp").expect("a root");
        let namespace = Self { root };
        for dir in [
            "home", "ah-home", "run", "rec", "xs", "xd", "xc", "xk", "ws", "logs",
        ] {
            std::fs::create_dir_all(namespace.path(dir)).expect("create a directory");
        }
        for dir in ["projects", "sessions"] {
            std::fs::create_dir_all(namespace.claude().join(dir)).expect("create the home");
        }
        namespace
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn claude(&self) -> PathBuf {
        self.path("claude")
    }

    /// The socket of the first daemon, which its recorders are handed: gone
    /// with it, as a daemon's launch executor's is.
    fn handed_socket(&self) -> PathBuf {
        self.path("run/tm.sock")
    }

    /// The socket its successor serves, which the recorders know as their
    /// daemon's stable one (`--daemon-socket`).
    fn stable_socket(&self) -> PathBuf {
        self.path("run/stable.sock")
    }

    fn command(&self, log: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        // No endpoint, state or agent home of the runner's own environment.
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|name| {
                ["AH_", "_AH", "CLAUDE", "XDG_"].iter().any(|prefix| name.starts_with(prefix))
            }) {
                command.env_remove(name);
            }
        }
        let output = std::fs::File::create(self.path(&format!("logs/{log}.out"))).expect("output");
        command
            .env_remove("TMUX")
            .env_remove("LD_PRELOAD")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("HOME", self.path("home"))
            .env("AH_HOME", self.path("ah-home"))
            .env("XDG_STATE_HOME", self.path("xs"))
            .env("XDG_DATA_HOME", self.path("xd"))
            .env("XDG_CONFIG_HOME", self.path("xc"))
            .env("XDG_CACHE_HOME", self.path("xk"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("AH_SOCKET_DIR", self.path("run"))
            .env("AH_RECORDINGS_DIR", self.path("rec"))
            .env("AH_DAEMON_DB_PATH", self.path("ah-home/daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.path("ah-home/server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.path("run/ctl.sock"))
            .env("AH_ACTIVATION_STORE", self.path("activation"))
            // Not under `HOME`: a host's own file may name a server to enroll in.
            .env(
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                ah_test_private_daemon::absent_managed_config(&self.path("ah-home")),
            )
            .env("AH_LOG_FILE", self.path(&format!("logs/{log}.log")))
            // Only this test starts daemons here.
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env(ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV, "1")
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("RUST_LOG", "info,ah_agents=debug")
            .stdin(Stdio::null())
            .stderr(output.try_clone().expect("share the output"))
            .stdout(output);
        command
    }

    fn start_daemon(&self, generation: usize, socket: &Path) -> Child {
        let child = self
            .command(&format!("daemon-{generation}"))
            .args([
                "server",
                "start",
                "--no-access-point-loop",
                "--daemon-child",
            ])
            .args(["--idle-timeout", "600", "--rest-port", "0", "--pid-file"])
            .arg(self.path("ah-home/server.pid"))
            .arg("--control-sock")
            .arg(self.path("run/ctl.sock"))
            .arg("--task-manager-sock")
            .arg(socket)
            .arg("--acp-sock")
            .arg(self.path("run/acp.sock"))
            .arg("--recordings-dir")
            .arg(self.path("rec"))
            .spawn()
            .expect("start the daemon");
        wait_until(
            Duration::from_secs(120),
            "the daemon serves its socket",
            || std::os::unix::net::UnixStream::connect(socket).is_ok(),
        );
        child
    }
}

fn wait_until(within: Duration, what: &str, mut holds: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !holds() {
        assert!(Instant::now() < deadline, "not within {within:?}: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Stops the daemon that runs when the test ends, however it ends.
struct Daemon(Child);

impl Daemon {
    /// `SIGTERM`, as a replacement ends its predecessor.
    fn stop(&mut self) {
        // SAFETY: signals the child this test started and has not reaped.
        unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(30);
        while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            self.stop();
        }
    }
}

/// A process's read syscalls and CPU time so far.
fn cost(pid: u32) -> (u64, Duration) {
    let io = std::fs::read_to_string(format!("/proc/{pid}/io")).expect("the recorder runs");
    let reads = io
        .lines()
        .find_map(|line| line.strip_prefix("syscr: ")?.trim().parse().ok())
        .expect("a read counter");
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("the recorder runs");
    let fields = stat[stat.rfind(')').expect("a command name") + 2..]
        .split_whitespace()
        .collect::<Vec<_>>();
    let ticks = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    // SAFETY: sysconf has no preconditions.
    let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    (reads, Duration::from_secs_f64(ticks as f64 / per_second))
}

/// The reads a second and the fraction of a core each recorder uses.
fn measure(pids: &[u32]) -> Vec<(u64, f64)> {
    let started = Instant::now();
    let before = pids.iter().map(|pid| cost(*pid)).collect::<Vec<_>>();
    std::thread::sleep(WINDOW);
    let after = pids.iter().map(|pid| cost(*pid)).collect::<Vec<_>>();
    let seconds = started.elapsed().as_secs_f64();
    before
        .iter()
        .zip(&after)
        .map(|((reads, cpu), (reads_after, cpu_after))| {
            (
                ((reads_after - reads) as f64 / seconds) as u64,
                cpu_after.saturating_sub(*cpu).as_secs_f64() / seconds,
            )
        })
        .collect()
}

/// The open descriptors of `pid` whose target `wanted` accepts.
fn descriptors(pid: u32, wanted: impl Fn(&Path) -> bool) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("the recorder runs")
        .flatten()
        .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|target| wanted(&target)))
        .count()
}

/// Write the sub-agents other sessions of the home start.
fn write_other_sessions_subagents(projects: &Path) {
    for index in 0..OTHERS {
        let session = uuid::Uuid::new_v4().to_string();
        let dir = projects.join(format!("-other-{}", index % 20)).join(&session).join("subagents");
        std::fs::create_dir_all(&dir).expect("create a sub-agent directory");
        let record = serde_json::json!({
            "parentUuid": null, "isSidechain": true, "userType": "external",
            "cwd": "/other", "sessionId": session, "agentId": index.to_string(),
            "version": "test", "type": "user",
            "message": {"role": "user", "content": "another session's"},
            "uuid": uuid::Uuid::new_v4().to_string(),
            "timestamp": chrono::Utc::now().to_rfc3339(),
        });
        std::fs::write(
            dir.join(format!("agent-{index}.jsonl")),
            format!("{record}\n"),
        )
        .expect("write a sub-agent");
    }
}

/// The `session.native.discovery-watch` observations of the recording `ahr`
/// (the literal name is the documented one).
fn watch_reports(ahr: &Path) -> Vec<serde_json::Value> {
    let mut reader = ah_recorder::AhrReader::new(ahr).expect("open the recording");
    let mut reports = Vec::new();
    for event in reader.read_all_events().expect("read the recording") {
        let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&payload) else {
            continue;
        };
        if value["name"] == "session.native.discovery-watch" {
            let payload = value["payload"].as_str().expect("a JSON payload");
            reports.push(serde_json::from_str(payload).expect("a JSON payload"));
        }
    }
    reports
}

/// Run `program` as root of a user namespace of its own, without a network,
/// in a PID namespace that ends with it.
fn sandboxed(program: &Path) -> Command {
    let mut command = Command::new("unshare");
    command
        .args([
            "--user",
            "--map-root-user",
            "--net",
            // Whatever is left of it ends with it.
            "--pid",
            "--fork",
            "--kill-child",
            "--mount-proc",
            "--",
        ])
        .arg(program);
    command
}

/// Bring the sandbox's loopback interface up (`netdevice(7)`): the daemon
/// binds its REST endpoint there.
fn bring_loopback_up() {
    // SAFETY: a plain structure of integers and bytes, valid when zeroed.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    request.ifr_name[0] = b'l' as libc::c_char;
    request.ifr_name[1] = b'o' as libc::c_char;
    request.ifr_ifru.ifru_flags = (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").expect("a socket");
    // SAFETY: `socket` is open and `request` outlives the call, which reads it.
    let result = unsafe {
        libc::ioctl(
            std::os::fd::AsRawFd::as_raw_fd(&socket),
            libc::SIOCSIFFLAGS as _,
            &request,
        )
    };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
}

/// A recorder that cannot watch for itself while the daemon is replaced,
/// because the user's watches are used up just then, watches again
/// afterwards, and costs next to nothing. The work is done by
/// [`replacement_sandbox_child`].
#[test]
fn a_daemon_replacement_leaves_no_recorder_on_the_timer() {
    if !sandboxed(Path::new("test"))
        .args(["-w", WATCH_LIMIT])
        .status()
        .is_ok_and(|status| status.success())
    {
        ci_skip_tracker::skip_void!(
            "a user namespace with its own inotify limit is not available on this host"
        );
    }
    let output = sandboxed(&std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "replacement_sandbox_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(SANDBOX_ENV, "1")
        .output()
        .expect("run the sandbox");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("replacement: checked"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The body of [`a_daemon_replacement_leaves_no_recorder_on_the_timer`], in
/// its sandbox; nothing outside of it.
#[test]
fn replacement_sandbox_child() {
    let of_the_host = std::fs::read_to_string("/proc/self/uid_map")
        .is_ok_and(|map| map.split_whitespace().last() == Some("4294967295"));
    if std::env::var_os(SANDBOX_ENV).is_none() || of_the_host {
        return;
    }
    bring_loopback_up();
    let limit = std::fs::read_to_string(WATCH_LIMIT).expect("the sandbox's limit");
    let set_limit = |limit: &str| std::fs::write(WATCH_LIMIT, limit).expect("set the limit");
    let mut log = FailureLog::new("discovery-watch", "daemon-replacement");
    let namespace = Namespace::new();
    let mut daemon = Daemon(namespace.start_daemon(1, &namespace.handed_socket()));
    let mut tree = ProcessTree::new("discovery_watch_daemon_replacement");
    let mut pids = Vec::new();
    for index in 0..RECORDERS {
        let workspace = namespace.path(&format!("ws/{index}"));
        std::fs::create_dir_all(&workspace).expect("create a workspace");
        let env = |name: &str, value: &Path| format!("{name}={}", value.display());
        let mut command = namespace.command(&format!("recorder-{index}"));
        command
            .args([
                "agent",
                "record",
                "--headless",
                "--agent-software",
                "claude",
            ])
            .args(["--session-id", &format!("ses-dwdr-{index}")])
            .arg("--task-manager-socket")
            .arg(namespace.handed_socket())
            // As the runner of a supervised launch is started.
            .args(["--execution-epoch", "1", "--daemon-socket"])
            .arg(namespace.stable_socket())
            .arg("--out-file")
            .arg(namespace.path(&format!("rec/{index}.ahr")))
            .args(["--env", &env("CLAUDE_CONFIG_DIR", &namespace.claude())])
            .args(["--env", &env("HOME", &namespace.path("home"))])
            .args(["--", "sleep", "3600"])
            .current_dir(&workspace);
        pids.push(tree.spawn(&mut command).expect("start a recorder").id());
    }
    wait_until(
        Duration::from_secs(180),
        "every recorder subscribes",
        || {
            (0..RECORDERS).all(|index| {
                std::fs::read_to_string(namespace.path(&format!("logs/recorder-{index}.log")))
                    .is_ok_and(|log| {
                        log.contains("the daemon watches native session roots for this recording")
                    })
            })
        },
    );
    let own_watches = |pids: &[u32]| {
        pids.iter()
            .filter(|pid| {
                descriptors(**pid, |target| target.as_os_str() == "anon_inode:inotify") > 0
            })
            .count()
    };
    assert_eq!(own_watches(&pids), 0, "every recorder uses the daemon's");
    write_other_sessions_subagents(&namespace.claude().join("projects"));

    // The replacement, while there is no watch for any recorder.
    set_limit("1");
    let failed = Instant::now();
    daemon.stop();
    daemon = Daemon(namespace.start_daemon(2, &namespace.stable_socket()));
    std::thread::sleep(Duration::from_secs(5));
    let on_timer = own_watches(&pids);
    let during = measure(&pids);
    log.note(&format!(
        "on the timer (reads a second, cores): {during:?}; own watches: {on_timer}"
    ));
    set_limit(limit.trim());
    let return_within = failed.elapsed() * 2 + RETURN_MARGIN;
    let repaired = Instant::now();
    let over_budget = |measured: &[(u64, f64)]| {
        measured
            .iter()
            .filter(|(reads, cpu)| *reads > READS_PER_SECOND || *cpu > CPU_BUDGET)
            .count()
    };
    let mut after = measure(&pids);
    while over_budget(&after) > 0 && repaired.elapsed() < return_within {
        after = measure(&pids);
    }
    // Quiet for good, not between two passes.
    if over_budget(&after) == 0 {
        std::thread::sleep(return_within.saturating_sub(repaired.elapsed()));
        after = measure(&pids);
    }
    // Watched by the daemon that took over, at its own address. A recorder
    // that watched for itself meanwhile asks again every 2 minutes.
    let deadline = Instant::now() + Duration::from_secs(150);
    while own_watches(&pids) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(1));
    }
    let not_subscribed = own_watches(&pids);
    let transcripts = pids
        .iter()
        .map(|pid| descriptors(*pid, |target| target.starts_with(namespace.claude())))
        .max()
        .unwrap_or(0);
    log.note(&format!(
        "after the repair: {after:?}; most transcripts held open: {transcripts}"
    ));
    assert_eq!(on_timer, 0, "the recorders could watch; nothing was tested");
    assert_eq!(
        over_budget(&after),
        0,
        "recorders still rescan on a timer after the daemon was replaced \
         (reads a second, cores): {after:?}"
    );
    assert_eq!(
        not_subscribed, 0,
        "recorders that do not find the daemon's successor watch for themselves"
    );
    assert!(
        transcripts < 10,
        "a recorder holds {transcripts} transcripts of other sessions open"
    );

    // Each says why it could not watch, and that it watches again.
    for pid in &pids {
        // SAFETY: signals a recorder this test started and still owns.
        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGTERM) };
    }
    wait_until(Duration::from_secs(60), "every recorder has ended", || {
        pids.iter().all(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
                stat[stat.rfind(')').unwrap_or(0)..].starts_with(") Z")
            })
        })
    });
    for index in 0..RECORDERS {
        let reports = watch_reports(&namespace.path(&format!("rec/{index}.ahr")));
        log.note(&format!("recorder {index}: {reports:?}"));
        let ways = reports.iter().map(|report| report["by"].as_str()).collect::<Vec<_>>();
        // The daemon as a rule; its own watcher when the daemon answered late.
        assert_eq!(ways.len(), 2, "one fallback, one return: {reports:?}");
        assert_eq!(ways[0], Some("timer"), "{reports:?}");
        let reason = reports[0]["reason"].as_str().unwrap_or_default();
        assert!(
            reason.contains("inotify watch limit is exhausted"),
            "{reports:?}"
        );
        assert_eq!(reports[0]["watching"], false);
        assert_eq!(reports[1]["watching"], true);
    }
    drop(tree);
    drop(daemon);
    println!("replacement: checked");
}
