// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real daemon on a host that has neither Nomad nor ZFS keeps its log
//! free of the two reconciler warning loops of issue
//! `2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled`:
//!
//! - the cloud-lease reconciler (`ah_cli::agent::reconciler`) must not poll
//!   the built-in default Nomad address `http://127.0.0.1:4646` while
//!   `NOMAD_ADDR` is unset and no `nomad-job` lease exists
//!   (`specs/Durable-Execution-State-and-HA.md` §3);
//! - the local resource reconciler (`ah_fs_snapshots::reconciler`) must not
//!   report the ZFS provider degraded when the `zfs` executable is not
//!   installed and the ledger holds no ZFS intent
//!   (`specs/Task-Resource-Management.md` §5).
//!
//! `ah server start` runs as a child process with both reconciler intervals
//! shortened to one second (`AH_RECONCILE_INTERVAL_SECS`,
//! `AH_FS_RECONCILE_INTERVAL_SECS`), so a few periodic passes run within
//! seconds, and its log (`AH_LOG_FILE`) is read once they have.
//!
//! "No ZFS" is a `PATH` of the test's own: a directory of symlinks to every
//! executable on the inherited `PATH` except `zfs` and `zpool`, so the host's
//! ZFS installation (or lack of one) does not decide the outcome. "No Nomad"
//! is `NOMAD_ADDR` removed; nothing in the test listens on `127.0.0.1:4646`.
//!
//! # Mocks
//!
//! None: the real `ah` binary, its real reconcilers and the real system
//! command runner. The test runs in its own short `/tmp` root (Unix socket
//! paths must fit `SUN_LEN`) with `HOME`, `AH_HOME` and every XDG directory
//! redirected into it, and prints its log paths only on failure.

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;

/// Cold daemon start runs the database migrations; on a loaded shared host
/// that alone can take minutes.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the passes the test waits for may take, after the daemon is up.
const PASSES_TIMEOUT: Duration = Duration::from_secs(300);
/// The cloud-lease reconciler's info line, once per pass (startup and
/// periodic).
const CLOUD_PASS_DONE: &str = "M3: reconcile pass complete";
/// The local resource reconciler's info line after its first full-inventory
/// pass, which runs right after the startup passes.
const FS_BACKGROUND_PASS_DONE: &str = "M3/M10: background full-inventory pass complete";

/// The two warnings of the issue.
const NOMAD_WARNING: &str = "M3: inventory list failed";
const ZFS_WARNING: &str = "provider degraded";

/// Programs a host without ZFS does not have.
const ZFS_PROGRAMS: &[&str] = &["zfs", "zpool"];

/// Configuration that would make the daemon's `nomad-job` (or the Kubernetes
/// and EC2 endpoint overrides a test harness may export) a configured
/// orchestrator rather than "no Nomad" (`resolve_cloud_orchestrator`). Other
/// clouds a developer's shell configures may still be inventoried; the
/// assertions below look only at `nomad-job` and ZFS.
const CLOUD_CONFIGURATION: &[&str] = &[
    "NOMAD_ADDR",
    "NOMAD_TOKEN",
    "KUBE_API_SERVER",
    "KUBERNETES_SERVICE_HOST",
    "AWS_EC2_ENDPOINT",
];

/// Per-test isolated environment plus its log.
struct Env {
    root: PathBuf,
    pid_file: PathBuf,
    daemon_log: PathBuf,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Env {
    fn new(test_name: &str) -> Self {
        let root = PathBuf::from("/tmp").join(format!(
            "ahrq-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        for dir in [
            "home",
            "ah-home",
            "run",
            "recordings",
            "xdg-state",
            "xdg-data",
            "xdg-config",
            "xdg-cache",
            "bin",
        ] {
            std::fs::create_dir_all(root.join(dir)).expect("create the test root");
        }
        let log_path = root.join(format!("{test_name}.log"));
        let log = std::fs::File::create(&log_path).expect("create the test log");
        Self {
            pid_file: root.join("ah-home").join("server.pid"),
            daemon_log: root.join("daemon.log"),
            root,
            log_path,
            log,
        }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", line.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        let daemon_size = std::fs::metadata(&self.daemon_log).map(|m| m.len()).unwrap_or(0);
        format!(
            "log: {} ({size} bytes); daemon log: {} ({daemon_size} bytes)",
            self.log_path.display(),
            self.daemon_log.display(),
        )
    }

    fn daemon_log_text(&self) -> String {
        std::fs::read_to_string(&self.daemon_log).unwrap_or_default()
    }
}

/// A `PATH` directory holding a symlink to the first executable of every name
/// on the inherited `PATH`, except the ZFS programs. Returns the programs it
/// left out, for the test log.
fn path_without_zfs(bin: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut left_out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&inherited) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let path = entry.path();
            // `metadata` follows symlinks, as `execvp` does.
            let executable = std::fs::metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
            if !executable || !seen.insert(name.clone()) {
                continue;
            }
            if ZFS_PROGRAMS.iter().any(|program| name == *program) {
                left_out.push(path);
                continue;
            }
            std::os::unix::fs::symlink(&path, bin.join(&name)).expect("link a PATH program");
        }
    }
    left_out
}

/// A daemon process this test started directly; killed when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn spawn_daemon(env: &Env, path: &Path) -> Daemon {
    let root = &env.root;
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    for key in CLOUD_CONFIGURATION {
        cmd.env_remove(key);
    }
    cmd.env("PATH", path)
        .env("HOME", root.join("home"))
        .env("AH_HOME", root.join("ah-home"))
        .env("XDG_STATE_HOME", root.join("xdg-state"))
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("XDG_CACHE_HOME", root.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("AH_SOCKET_DIR", root.join("run"))
        .env("AH_RECORDINGS_DIR", root.join("recordings"))
        .env(
            "AH_DAEMON_DB_PATH",
            root.join("ah-home").join("daemon.sqlite"),
        )
        .env("AH_DAEMON_PID_FILE", &env.pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", root.join("run").join("ctl.sock"))
        .env("AH_ACTIVATION_STORE", root.join("activation-store"))
        // The test-suite wrapper exports a run-wide `AH_LOG_FILE`; this
        // daemon's log must be its own.
        .env("AH_LOG_FILE", &env.daemon_log)
        .env("RUST_LOG", "info")
        // Both reconcilers on, each on a one-second period. Explicitly: under
        // the test harness the local reconciler's ZFS full inventory runs
        // only when the test turns it on
        // (`ah_fs_snapshots::reestablish::full_inventory_includes`), and its
        // ZFS provider is what this test is about.
        .env("AH_FS_RECONCILE_ENABLED", "1")
        .env("AH_FS_RECONCILE_INTERVAL_SECS", "1")
        .env("AH_RECONCILE_INTERVAL_SECS", "1")
        // Keep the daemon away from host-wide resources it does not need here.
        .env("AH_LEAK_GC_ENABLED", "0")
        .env_remove("TMUX")
        .args([
            "server",
            "start",
            "--no-access-point-loop",
            "--daemon-child",
            "--idle-timeout",
            "600",
            "--rest-port",
            "0",
            "--pid-file",
        ])
        .arg(&env.pid_file)
        .arg("--control-sock")
        .arg(root.join("run").join("ctl.sock"))
        .arg("--task-manager-sock")
        .arg(root.join("run").join("tm.sock"))
        .arg("--acp-sock")
        .arg(root.join("run").join("acp.sock"))
        .arg("--recordings-dir")
        .arg(root.join("recordings"))
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(root.join("daemon.stdout.log")).expect("stdout log"))
        .stderr(std::fs::File::create(root.join("daemon.stderr.log")).expect("stderr log"));
    Daemon(cmd.spawn().expect("spawn ah server start"))
}

/// Wait until `done` holds for the daemon log, or fail with the log paths.
fn wait_for_log(env: &Env, daemon: &mut Daemon, what: &str, done: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + PASSES_TIMEOUT;
    loop {
        if done(&env.daemon_log_text()) {
            return;
        }
        if let Ok(Some(status)) = daemon.0.try_wait() {
            panic!("the daemon exited ({status}) before {what}; {}", env.hint());
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {PASSES_TIMEOUT:?} waiting for {what}; {}",
            env.hint()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Lines of the log that are warnings about `needle`.
fn warnings_about<'a>(log: &'a str, needle: &str) -> Vec<&'a str> {
    log.lines()
        .filter(|line| line.contains("WARN") && line.contains(needle))
        .collect()
}

#[test]
fn daemon_without_nomad_or_zfs_logs_no_reconciler_warnings() {
    let mut env = Env::new("daemon-reconcilers-without-substrates");
    let left_out = path_without_zfs(&env.root.join("bin"));
    env.note(format!("PATH programs left out: {left_out:?}"));
    let mut daemon = spawn_daemon(&env, &env.root.join("bin"));

    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while !matches!(read_pid_file_opt(&env.pid_file), Ok(Some(_))) {
        if let Ok(Some(status)) = daemon.0.try_wait() {
            panic!(
                "the daemon exited ({status}) before writing its pid file; {}",
                env.hint()
            );
        }
        assert!(
            Instant::now() < deadline,
            "the daemon did not write its pid file within {DAEMON_READY_TIMEOUT:?}; {}",
            env.hint()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    env.note("daemon is up");

    // The cloud reconciler's startup pass and two periodic passes.
    wait_for_log(
        &env,
        &mut daemon,
        "three cloud-lease reconcile passes",
        |log| {
            log.lines()
                .filter(|line| {
                    line.contains("ah_cli::agent::reconciler") && line.contains(CLOUD_PASS_DONE)
                })
                .count()
                >= 3
        },
    );
    // The local reconciler's startup passes and its first full inventory,
    // then a few one-second periodic passes (they log nothing at info).
    wait_for_log(
        &env,
        &mut daemon,
        "the local reconciler's full inventory",
        |log| log.contains(FS_BACKGROUND_PASS_DONE),
    );
    std::thread::sleep(Duration::from_secs(3));
    env.note("passes done");

    let log = env.daemon_log_text();
    let nomad: Vec<&str> = warnings_about(&log, NOMAD_WARNING)
        .into_iter()
        .filter(|line| line.contains("nomad-job"))
        .collect();
    let zfs = warnings_about(&log, ZFS_WARNING);
    let failed_passes = warnings_about(&log, "full reconcile pass failed");
    env.note(format!(
        "nomad warnings: {nomad:#?}\nzfs warnings: {zfs:#?}\nfailed passes: {failed_passes:#?}"
    ));
    assert!(
        nomad.is_empty() && zfs.is_empty() && failed_passes.is_empty(),
        "the reconcilers warned about substrates this host does not have:\n\
         nomad: {nomad:#?}\nzfs: {zfs:#?}\nfailed passes: {failed_passes:#?}\n{}",
        env.hint()
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}
