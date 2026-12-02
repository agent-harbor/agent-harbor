// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! An idle `ah claude` wrapper wakes on events, not on timers (RA-M4,
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`, AD-AREQ9
//! finding R6, `specs/Auto-Daemonization.md` § "Work that runs once per
//! host").
//!
//! The wrapper runs the recorder and the viewer around an agent. With the
//! agent waiting for its user, nothing happens that the wrapper must answer,
//! so it should be scheduled only when something does. Before RA-M4 it woke
//! at about 29 times a second from its own timers (the bench, merge base
//! `64c16f0d04`). This test starts a real wrapper around a stand-in agent,
//! lets the start-up burst pass, then counts its voluntary context switches
//! (a thread woken from a sleep: the bench's proxy for a wakeup; the
//! involuntary ones are the host's load) per thread from
//! `/proc/<pid>/task/*/status` over a minute of idleness.
//!
//! **The budget is interim.** The plan's target is fewer than two a second in
//! total ([`TARGET_WAKEUPS_PER_SECOND`]). RA-M4 reaches about six: what is
//! left is one 1 Hz wake of the recorder loop (the relay heartbeat, which
//! lets the watchdog tell a wedged loop from an idle one, and the account
//! tick), at about four context switches a wake, and the 15 s checkpoint
//! heartbeat. RA-M4b removes the heartbeat (the loop is marked parked while
//! it waits; the watchdog flags a stall only when it is not), after RA-M3 and
//! RA-M11 have made the account tick a deadline, and tightens
//! [`INTERIM_WAKEUPS_PER_SECOND`] to the target. Until then this test holds
//! the gain: the budget is well under the 29 a second it replaced.
//!
//! The 50 ms transcript poll (R3, `ingest-watch`) is a thread of the
//! wrapper's own and is not RA-M4's: while it is there, its threads are
//! named in [`R3_POLL_THREADS`] and left out of the total (they are still
//! printed). The list empties when R3 lands.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. Tmux runs on
//! a private server (`common/private_tmux.rs`) with `TMUX` unset, and the
//! launch gets an isolated `AH_HOME`.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

const SUITE: &str = "idle-wrapper-wakeups";

/// How long the agent may take to start.
const AGENT_START_BUDGET: Duration = Duration::from_secs(60);

/// The start-up burst, which the bench also leaves out of its idle reading.
const SETTLE: Duration = Duration::from_secs(20);

/// The idle window counted.
const WINDOW: Duration = Duration::from_secs(60);

/// The plan's target for an idle wrapper (RA-M4b): voluntary context switches
/// per second, all threads of the wrapper.
const TARGET_WAKEUPS_PER_SECOND: f64 = 2.0;

/// The budget this test holds today (RA-M4): measured 5.4 to 6.0 on a quiet
/// host and up to 7.5 under a load of 30, against 28.6 before RA-M4.
const INTERIM_WAKEUPS_PER_SECOND: f64 = 9.0;

/// Thread names (the start of `comm`) of R3's transcript poll, not counted
/// while R3 is still there.
const R3_POLL_THREADS: &[&str] = &[];

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn write_script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, format!("#!/bin/sh\n{body}"))
        .expect("write a script");
}

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn tmux_out(tmux: &PrivateTmux, args: &[&str]) -> String {
    let out = tmux.command().args(args).reliable_output().expect("run tmux");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Every variable of the test process that would change where a launch goes.
fn ambient_names() -> Vec<String> {
    let mut names: Vec<String> = [
        "XDG_CACHE_HOME",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "IN_AGENT_SHELL",
        "LD_PRELOAD",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    names.extend(
        std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| name.starts_with("AH_")),
    );
    names.sort();
    names.dedup();
    names
}

/// Kills the stand-in agent and stops the runner unit named after its session,
/// however the test ends.
struct Cleanup {
    pid_file: PathBuf,
    session_file: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let read = |path: &Path| {
            std::fs::read_to_string(path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(pid) = read(&self.pid_file) {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        if let Some(session) = read(&self.session_file) {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("ah-runner-{session}.service"))
                .status();
        }
    }
}

/// One thread's name and voluntary context switches.
#[derive(Debug, Clone)]
struct ThreadReading {
    name: String,
    switches: u64,
}

/// Every thread of `pid`, by thread id, from `/proc/<pid>/task/*`.
fn read_threads(pid: &str) -> BTreeMap<u32, ThreadReading> {
    let mut threads = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return threads;
    };
    for entry in entries.flatten() {
        let Some(tid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let field = |key: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|rest| rest.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        let name = status
            .lines()
            .find_map(|line| line.strip_prefix("Name:"))
            .map(|name| name.trim().to_string())
            .unwrap_or_default();
        threads.insert(
            tid,
            ThreadReading {
                name,
                switches: field("voluntary_ctxt_switches:"),
            },
        );
    }
    threads
}

/// Per-thread context switches between two readings (a thread that started in
/// between counts from zero), as (name, switches).
fn deltas(
    before: &BTreeMap<u32, ThreadReading>,
    after: &BTreeMap<u32, ThreadReading>,
) -> Vec<(u32, String, u64)> {
    after
        .iter()
        .map(|(tid, now)| {
            let was = before.get(tid).map_or(0, |was| was.switches);
            (*tid, now.name.clone(), now.switches.saturating_sub(was))
        })
        .collect()
}

#[test]
fn an_idle_wrapper_has_no_periodic_wakeups_of_its_own() {
    let mut log = FailureLog::new(SUITE, "idle-wrapper");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let (ah_home, home, repo, scripts) = (
        base.join("ah-home"),
        base.join("home"),
        base.join("repo"),
        base.join("scripts"),
    );
    for dir in [&ah_home, &home, &repo, &scripts] {
        std::fs::create_dir_all(dir).expect("create fixture dir");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=T",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );

    let pid_file = base.join("agent.pid");
    let session_file = base.join("agent.session");
    let agent = scripts.join("fake-claude");
    // Answers version probes, then waits on its input like an agent waiting
    // for its user (the bench's stand-in).
    write_script(
        &agent,
        &format!(
            "case \" $* \" in *\" --version \"*) echo '2.1.312 (Claude Code)'; exit 0;; esac\n\
             echo \"$$\" > '{pid}'\n\
             echo \"$AH_SESSION_ID\" > '{session}'\n\
             exec cat > /dev/null\n",
            pid = pid_file.display(),
            session = session_file.display(),
        ),
    );
    let _cleanup = Cleanup {
        pid_file: pid_file.clone(),
        session_file,
    };

    let mut prelude = String::new();
    for name in ambient_names() {
        prelude.push_str(&format!("unset {name}\n"));
    }
    for (name, value) in [
        ("HOME", home.display().to_string()),
        ("AH_HOME", ah_home.display().to_string()),
        ("AH_CACHE_HOME", ah_home.join("cache").display().to_string()),
        ("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key".to_string()),
        ("AH_CLAUDE_BINARY", agent.display().to_string()),
        ("AH_LOG_LEVEL", "error".to_string()),
    ] {
        prelude.push_str(&format!("export {name}={}\n", shell_quote(&value)));
    }
    let launch = scripts.join("launch.sh");
    // `exec`: the pane's process is the wrapper itself.
    write_script(
        &launch,
        &format!(
            "{prelude}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo}\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&ah_bin().display().to_string()),
        ),
    );

    let tmux_dir = TempDir::new().expect("tmux dir");
    let tmux = PrivateTmux::start(tmux_dir.path(), "idle-wrap", "sleep 3600\n", 120, 40);
    tmux_out(&tmux, &["set-option", "-g", "remain-on-exit", "on"]);
    let command = format!("sh {}", shell_quote(&launch.display().to_string()));
    let pane = tmux_out(
        &tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    );
    let wrapper_pid = tmux_out(
        &tmux,
        &["display-message", "-p", "-t", &pane, "#{pane_pid}"],
    );

    let started = Instant::now();
    let mut agent_started = false;
    while started.elapsed() < AGENT_START_BUDGET {
        if std::fs::read_to_string(&pid_file).is_ok_and(|pid| !pid.trim().is_empty()) {
            agent_started = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log.note(&format!(
        "wrapper pid {wrapper_pid}; agent started: {agent_started} after {:?}\nlaunch pane:\n{}",
        started.elapsed(),
        tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane])
    ));
    assert!(
        agent_started,
        "the agent did not start within {AGENT_START_BUDGET:?}, so there is no idle wrapper to \
         measure (see {})",
        log.path().display()
    );

    std::thread::sleep(SETTLE);
    let before = read_threads(&wrapper_pid);
    assert!(
        !before.is_empty(),
        "the wrapper (pid {wrapper_pid}) has no threads: it is gone (see {})",
        log.path().display()
    );
    let window_start = Instant::now();
    std::thread::sleep(WINDOW);
    let after = read_threads(&wrapper_pid);
    let seconds = window_start.elapsed().as_secs_f64();

    let mut rows = deltas(&before, &after);
    rows.sort_by_key(|(_, _, switches)| std::cmp::Reverse(*switches));
    let mut table = String::new();
    let mut counted = 0u64;
    for (tid, name, switches) in &rows {
        let excluded = R3_POLL_THREADS.iter().any(|prefix| name.starts_with(prefix));
        if !excluded {
            counted += switches;
        }
        table.push_str(&format!(
            "{tid:>8} {name:<16} {:>8.2}/s{}\n",
            *switches as f64 / seconds,
            if excluded {
                "  (R3's poll, not counted)"
            } else {
                ""
            }
        ));
    }
    let rate = counted as f64 / seconds;
    log.note(&format!(
        "idle wrapper, {seconds:.1} s: {rate:.2} wakeups/s counted\n{table}"
    ));
    eprintln!("idle wrapper: {rate:.2} wakeups/s\n{table}");
    assert!(
        rate < INTERIM_WAKEUPS_PER_SECOND,
        "an idle wrapper woke {rate:.2} times a second (interim budget \
         {INTERIM_WAKEUPS_PER_SECOND}, target {TARGET_WAKEUPS_PER_SECOND}); \
         threads:\n{table}(see {})",
        log.path().display()
    );
}
