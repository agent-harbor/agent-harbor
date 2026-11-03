// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A recorder whose daemon keeps failing to start leaves no zombies behind.
//!
//! `ah agent record` (the recorder behind every `ah claude`) starts the local
//! daemon when it cannot reach one, and keeps retrying while it stays
//! unreachable. Every daemon it started was its child and it never waited for
//! them, so each failed start-up attempt stayed a zombie for the recorder's
//! whole life: long-running 0.6.16 launchers held 20,000 to 42,000 each
//! against a daemon that refused a database a newer build had migrated
//! (`issues/2026-11-03-an-ah-launcher-never-reaps-the-daemons-it-spawns.org`).
//!
//! The daemon is made to fail deterministically through the production
//! `AH_BIN` override the recorder spawns its daemon from: a wrapper that runs
//! the real `ah` for everything except `daemon serve`, which records its pid
//! and exits 1. The agent is `sleep`. The recorder projects its session events
//! to the daemon only when it is given a task-manager socket, as `ah claude`
//! gives it, so the test passes one. While the recorder is still running, the
//! test reads its children from `/proc/<recorder>/task/*/children` and asserts
//! that none of the failed daemons is still among them.
//!
//! The lower layer (`spawn_detached`, `ensure_daemon_running`) is pinned by
//! `crates/ah-server/tests/detached_child_reaping.rs`.
//!
//! @tag daemon
//! @tag recorder
//! @spec specs/Auto-Daemonization.md

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long the recorded agent runs: long enough for the recorder to have
/// tried, and failed, to start its daemon before the test looks.
const AGENT_SECONDS: u64 = 20;

/// How long to wait for the first failed daemon start-up after launch.
const FIRST_ATTEMPT_DEADLINE: Duration = Duration::from_secs(60);

/// How long an exited daemon may stay unreaped. Reaping follows the exit at
/// once; an unreaped daemon stays a zombie for the recorder's whole life, so
/// it fails at this bound however wide the bound is.
const REAP_BUDGET: Duration = Duration::from_secs(5);

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// The pids among `pids` that are, right now, still children of `parent`
/// (running, or exited and not yet reaped), each with its state letter.
fn children_of_among(parent: u32, pids: &[u32]) -> Vec<(u32, String)> {
    let mut children = Vec::new();
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{parent}/task")) else {
        return Vec::new();
    };
    for task in tasks.flatten() {
        let Ok(list) = std::fs::read_to_string(task.path().join("children")) else {
            continue;
        };
        children.extend(list.split_whitespace().filter_map(|pid| pid.parse::<u32>().ok()));
    }
    pids.iter()
        .copied()
        .filter(|pid| children.contains(pid))
        .map(|pid| {
            let state = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    stat.rsplit_once(')')
                        .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_string))
                })
                .unwrap_or_else(|| "?".to_string());
            (pid, state)
        })
        .collect()
}

fn recorded_pids(file: &Path) -> Vec<u32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[test]
fn a_recorder_reaps_every_daemon_that_fails_to_start() {
    // Short and under /tmp: Unix socket paths are bounded at 108 bytes.
    let root = tempfile::Builder::new().prefix("ah-rfd-").tempdir_in("/tmp").expect("tempdir");
    let ah_home = root.path().join("h");
    let sockets = root.path().join("s");
    let runtime = root.path().join("r");
    for dir in [&ah_home, &sockets, &runtime] {
        std::fs::create_dir_all(dir).expect("create fixture directory");
    }
    let daemon_pids = root.path().join("daemon-pids");

    // Outside the tempdir, so it survives a failure (AGENTS.md: every test
    // writes a unique log and a failure names it).
    let log_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recorder-reaps-failed-daemons");
    std::fs::create_dir_all(&log_dir).expect("create log dir");
    let log = log_dir.join(format!("recorder-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let log_ref = || {
        let size = std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0);
        format!("{} ({size} bytes)", log.display())
    };

    // `daemon serve` fails the way a daemon refusing its database does: it
    // exits 1 during initialisation. `$$` is the shell the recorder forked.
    let wrapper = root.path().join("ah-failing-daemon");
    ah_test_process_tree::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in *' daemon serve '*) echo $$ >> '{pids}'; exit 1 ;; esac\n\
             exec '{ah}' \"$@\"\n",
            pids = daemon_pids.display(),
            ah = ah_bin().display(),
        ),
    )
    .expect("write the failing-daemon wrapper");

    let mut command = Command::new(ah_bin());
    command
        .args([
            "agent",
            "record",
            "--headless",
            "--session-id",
            "reap-failed-daemons",
        ])
        .arg("--task-manager-socket")
        .arg(sockets.join("tm.sock"))
        .arg("--out-file")
        .arg(root.path().join("session.ahr"))
        .args(["--", "sleep", &AGENT_SECONDS.to_string()])
        .current_dir(root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("HOME", root.path())
        .env("AH_HOME", &ah_home)
        .env("AH_BIN", &wrapper)
        .env("AH_LOG_FILE", &log)
        .env("RUST_LOG", "ah_tui=debug,ah_server=debug")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_CACHE_HOME", root.path().join("cache"))
        .env("AH_CACHE_HOME", root.path().join("cache").join("ah"))
        // Repointed rather than removed: the suite may export a shared daemon
        // identity, and inheriting it would adopt a daemon this test does not
        // own instead of failing to start one.
        .env("AH_SOCKET_DIR", &sockets)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .env("AH_DAEMON_PID_FILE", ah_home.join("server.pid"))
        .env("AH_DAEMON_CONTROL_SOCK", ah_home.join("daemon.sock"));
    for key in [
        "AH_SESSION_ID",
        "AH_TASK_MANAGER_SOCKET",
        "AH_TASK_MANAGER_DIRECT_SOCKET",
        "AH_RECORDINGS_DIR",
        "AH_RECORD_OUT_FILE",
        "AH_REMOTE_SERVER",
        "AH_REST_BASE_URL",
        "AH_API_BASE_URL",
        "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
        "AH_DAEMON_INPROC",
        "IN_AGENT_SHELL",
        "TMUX",
        "TMUX_PANE",
    ] {
        command.env_remove(key);
    }
    let mut recorder = command.spawn().expect("spawn ah agent record");
    let recorder_pid = recorder.id();

    // Wait for the recorder to have tried, and failed, to start its daemon.
    let deadline = Instant::now() + FIRST_ATTEMPT_DEADLINE;
    while recorded_pids(&daemon_pids).is_empty() {
        if Instant::now() >= deadline || recorder.try_wait().ok().flatten().is_some() {
            let _ = recorder.kill();
            let _ = recorder.wait();
            panic!(
                "the recorder never tried to start its daemon (or exited first); log {}",
                log_ref()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Every failed attempt the recorder has made so far must be reaped while
    // the recorder is still running. A failure is judged only once its reap
    // budget has passed, so a just-exited attempt is not mistaken for a leak.
    std::thread::sleep(REAP_BUDGET);
    let attempts = recorded_pids(&daemon_pids);
    let deadline = Instant::now() + REAP_BUDGET;
    let unreaped = loop {
        let unreaped = children_of_among(recorder_pid, &attempts);
        if unreaped.iter().all(|(_, state)| state != "Z") || Instant::now() >= deadline {
            break unreaped;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let still_running = recorder.try_wait().ok().flatten().is_none();

    let _ = recorder.kill();
    let _ = recorder.wait();

    assert!(
        still_running,
        "the recorder exited before the test could inspect its children, so the check \
         proves nothing; lengthen AGENT_SECONDS; log {}",
        log_ref()
    );
    let zombies: Vec<_> = unreaped.into_iter().filter(|(_, state)| state == "Z").collect();
    assert!(
        zombies.is_empty(),
        "{} of the recorder's {} failed daemon start-up attempt(s) {attempts:?} are \
         unreaped zombie children of recorder {recorder_pid}: {zombies:?}; log {}",
        zombies.len(),
        attempts.len(),
        log_ref()
    );
}
