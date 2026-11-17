// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A foreground `ah claude` launch starts its agent while another process
//! holds the daemon database's migration lock
//! (issue `2026-11-03-an-ah-agent-launch-hangs-blank-after-its-daemon-is-replaced`).
//!
//! On 2026-11-04 `ai --ah-lite claude --resume <id>` launches on three fleet
//! hosts went blank for about two minutes after "stalls in the session's
//! commands are delivered per [anti_halting.process_timeouts]", with nothing
//! more in the log and no recording. The same symptom follows from holding
//! `<daemon.sqlite>.migrate.lock`: every `ah_local_db` open takes that `flock`
//! for its whole migration, and the launch waited on it without a bound and
//! without a word. Here another process (this test) holds the lock for the
//! whole run, and the launch must still start the agent, well inside the
//! budget: an open of a database this build already migrated takes no lock,
//! and the launch's optional opens that would wait give up after a few
//! seconds (both covered in `ah-local-db`'s unit tests).
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. Tmux runs on
//! a private server (`common/private_tmux.rs`) with `TMUX` unset, and the
//! launch gets an isolated `AH_HOME`, database and socket directory, so the
//! host's daemon, its database and its sessions are never touched. Only
//! processes this test started are signalled: everything the warm-up and the
//! launch start carries an [`ah_test_process_tree::ProcessTree`]'s marker and
//! is torn down with it, the daemon is stopped by the PID in its PID file
//! ([`private_daemon::PrivateDaemon`]), and the stand-in agent by the PID it
//! recorded. Nothing is killed by name or command-line pattern.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fs2::FileExt as _;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

#[path = "common/recorded_process.rs"]
mod recorded_process;
use recorded_process::RecordedProcess;

const SUITE: &str = "launch-held-migration-lock";

/// How long the launch may take to start the agent while the lock is held.
/// The silent wait observed on the fleet lasted two minutes and more.
const AGENT_START_BUDGET: Duration = Duration::from_secs(30);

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

/// Every variable of the test process that would change where a launch goes:
/// all `AH_*` (the test wrapper's daemon and socket paths, an enclosing
/// session's markers), the dev shell's cache and target locations, and an
/// enclosing agent session's command-trace shim.
fn ambient_names() -> Vec<String> {
    let mut names: Vec<String> = [
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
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

/// Every process whose command line names `root`, with what each of its
/// threads waits in (`/proc/<pid>/task/<tid>/wchan`, readable without
/// privileges).
fn processes_under(root: &Path) -> String {
    let needle = root.display().to_string();
    let mut out = String::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
            .unwrap_or_default();
        if !cmdline.contains(&needle) {
            continue;
        }
        let mut waits: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/task"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|task| std::fs::read_to_string(task.path().join("wchan")).ok())
            .collect();
        waits.sort();
        waits.dedup();
        out.push_str(&format!("{pid} waits={waits:?} {cmdline}\n"));
    }
    out
}

/// Stops what the launch started outside the test's process tree, however
/// the test ends: the stand-in agent by the PID it recorded (checked against
/// the start time read when the test saw it start, so a reused PID is never
/// signalled), and the runner unit named after its session. Runs before the
/// daemon's stop and the tree's teardown (everything carrying its marker: the
/// warm-up, the launch, its recorder).
struct Cleanup {
    agent: Option<RecordedProcess>,
    session_file: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(agent) = self.agent {
            agent.kill();
        }
        let session = std::fs::read_to_string(&self.session_file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(session) = session {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("ah-runner-{session}.service"))
                .status();
        }
    }
}

#[test]
fn launch_starts_the_agent_while_the_database_migration_lock_is_held() {
    let mut log = FailureLog::new(SUITE, "migration-lock-held");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let (ah_home, home, repo, scripts, run, xdg) = (
        base.join("ah-home"),
        base.join("home"),
        base.join("repo"),
        base.join("scripts"),
        base.join("run"),
        base.join("xdg"),
    );
    for dir in [&ah_home, &home, &repo, &scripts, &run, &xdg] {
        std::fs::create_dir_all(dir).expect("create fixture dir");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    let database = ah_home.join("daemon.sqlite");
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
    write_script(
        &agent,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
             echo \"$$\" > '{pid}'\n\
             echo \"$AH_SESSION_ID\" > '{session}'\n\
             exec sleep 300\n",
            pid = pid_file.display(),
            session = session_file.display(),
        ),
    );
    // Declared in this order so they are dropped in reverse: the agent and
    // the runner unit first, then the daemon (by its PID file, while it still
    // runs), then every process carrying the tree's marker.
    let mut tree = ah_test_process_tree::ProcessTree::new("launch_with_held_migration_lock");
    let _daemon = PrivateDaemon::new(&ah_home);
    let mut cleanup = Cleanup {
        agent: None,
        session_file,
    };

    let mut prelude = String::new();
    for name in ambient_names() {
        prelude.push_str(&format!("unset {name}\n"));
    }
    // Everything the warm-up and the launch start inherits the tree's marker,
    // including what the launch runs in the private tmux server's pane, which
    // the tree did not spawn.
    prelude.push_str(&format!("export {}=1\n", tree.marker()));
    for (name, value) in [
        ("HOME", home.display().to_string()),
        ("AH_HOME", ah_home.display().to_string()),
        ("AH_CACHE_HOME", ah_home.join("cache").display().to_string()),
        ("AH_DAEMON_DB_PATH", database.display().to_string()),
        ("AH_SOCKET_DIR", run.display().to_string()),
        ("XDG_RUNTIME_DIR", run.display().to_string()),
        ("XDG_STATE_HOME", xdg.join("state").display().to_string()),
        ("XDG_DATA_HOME", xdg.join("data").display().to_string()),
        ("XDG_CONFIG_HOME", xdg.join("config").display().to_string()),
        ("XDG_CACHE_HOME", xdg.join("cache").display().to_string()),
        ("AH_LOG_FILE", base.join("ah.log").display().to_string()),
        ("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key".to_string()),
        ("AH_CLAUDE_BINARY", agent.display().to_string()),
    ] {
        prelude.push_str(&format!("export {name}={}\n", shell_quote(&value)));
    }
    // The fleet launches found the host's daemon running and healthy: start
    // this test's own daemon first (an observer command autospawns it), so
    // only the launch's own waits are under test.
    let warm_up = scripts.join("warm-up.sh");
    write_script(
        &warm_up,
        &format!(
            "{prelude}cd {repo}\nexec {ah} session list\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&ah_bin().display().to_string()),
        ),
    );
    let warm = tree.output(Command::new("sh").arg(&warm_up)).expect("run the warm-up");
    log.note(&format!(
        "warm-up: {} {}",
        warm.status,
        String::from_utf8_lossy(&warm.stderr)
    ));
    assert!(
        std::fs::metadata(ah_home.join("server.pid")).is_ok(),
        "the warm-up did not start the daemon (see {})",
        log.path().display()
    );

    // Another process's migration in progress: the lock every open of this
    // database takes (`ah_local_db`'s `<db>.migrate.lock` sibling), held by
    // this test until it ends.
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(ah_home.join("daemon.sqlite.migrate.lock"))
        .expect("open the migration lock");
    lock_file.lock_exclusive().expect("hold the migration lock");

    let launch = scripts.join("launch.sh");
    write_script(
        &launch,
        &format!(
            "{prelude}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo} -- --resume 00000000-0000-4000-8000-000000000000\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&ah_bin().display().to_string()),
        ),
    );

    let tmux_dir = TempDir::new().expect("tmux dir");
    let tmux = PrivateTmux::start(tmux_dir.path(), "migration-lock", "sleep 3600\n", 120, 40);
    tmux_out(&tmux, &["set-option", "-g", "remain-on-exit", "on"]);
    let started = Instant::now();
    let command = format!("sh {}", shell_quote(&launch.display().to_string()));
    let pane = tmux_out(
        &tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    );

    let mut agent_started = false;
    while started.elapsed() < AGENT_START_BUDGET {
        if std::fs::read_to_string(&pid_file).is_ok_and(|pid| !pid.trim().is_empty()) {
            agent_started = true;
            cleanup.agent = RecordedProcess::capture(&pid_file);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let launch_log = std::fs::read_to_string(base.join("ah.log")).unwrap_or_default();
    log.note(&format!(
        "agent started: {agent_started} after {:?}",
        started.elapsed()
    ));
    log.note(&format!(
        "launch pane:\n{}",
        tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane])
    ));
    log.note(&format!("launch log:\n{launch_log}"));
    if !agent_started {
        // What every process of the launch waits on, and who holds the
        // lock, so a failure names its wait. The root is kept as evidence.
        log.note(&format!(
            "processes under the root:\n{}",
            processes_under(&base)
        ));
        log.note(&format!(
            "/proc/locks:\n{}",
            std::fs::read_to_string("/proc/locks").unwrap_or_default()
        ));
        log.note(&format!("evidence kept in {}", root.keep().display()));
    }
    assert!(
        agent_started,
        "the agent did not start within {AGENT_START_BUDGET:?} while the database migration \
         lock was held (see {})",
        log.path().display()
    );
    drop(lock_file);
}
