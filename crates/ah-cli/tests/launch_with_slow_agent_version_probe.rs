// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A foreground `ah claude` launch whose agent answers its first `--version`
//! only after every probe bound has passed still starts the agent
//! (issue `2026-11-03-an-ah-agent-launch-hangs-blank-after-its-daemon-is-replaced`).
//!
//! On high-mem-server a launch logged "the agent's --version probe did not
//! answer in time; treating the version as unknown" and then nothing, with no
//! agent child, while a cold `claude --version` took 40 s once and 0.02 s
//! after. This test is that scenario: the stand-in agent's first `--version`
//! sleeps 40 s (past the recorded launch's 5 s probe and `ah agent start`'s
//! 15 s one), every later one answers at once, and the agent must start. A
//! launch never waits on the version: it is metadata, and a probe that does
//! not answer is treated as unknown.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. Tmux runs on
//! a private server (`common/private_tmux.rs`) with `TMUX` unset, and the
//! launch gets an isolated `AH_HOME`, so the host's daemon and sessions are
//! never touched.

use ah_process_output::ReliableOutput;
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

const SUITE: &str = "launch-slow-version-probe";

/// How long the stand-in agent's first `--version` takes: longer than every
/// version probe bound a launch applies.
const FIRST_VERSION_DELAY_SECS: u64 = 40;

/// How long the launch may take to start the agent. Well below the first
/// probe's delay, so a launch that waited for that probe fails.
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
/// session's markers) and the dev shell's cache and target locations.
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

#[test]
fn launch_starts_the_agent_when_its_first_version_probe_is_slow() {
    let mut log = FailureLog::new(SUITE, "first-version-probe-slow");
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

    let probes = base.join("version-probes.log");
    let pid_file = base.join("agent.pid");
    let session_file = base.join("agent.session");
    let first_done = base.join("first-version-probe-started");
    let agent = scripts.join("fake-claude");
    write_script(
        &agent,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then\n\
             \x20 echo \"$(date +%s.%N) $$\" >> '{probes}'\n\
             \x20 if [ ! -e '{first}' ]; then touch '{first}'; sleep {FIRST_VERSION_DELAY_SECS}; fi\n\
             \x20 echo '2.1.312 (Claude Code)'; exit 0\n\
             fi\n\
             echo \"$$\" > '{pid}'\n\
             echo \"$AH_SESSION_ID\" > '{session}'\n\
             exec sleep 300\n",
            probes = probes.display(),
            first = first_done.display(),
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
    write_script(
        &launch,
        &format!(
            "{prelude}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo} -- --resume 00000000-0000-4000-8000-000000000000\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&ah_bin().display().to_string()),
        ),
    );

    let tmux_dir = TempDir::new().expect("tmux dir");
    let tmux = PrivateTmux::start(tmux_dir.path(), "slow-probe", "sleep 3600\n", 120, 40);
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
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log.note(&format!(
        "agent started: {agent_started} after {:?}; version probes: {:?}",
        started.elapsed(),
        std::fs::read_to_string(&probes).unwrap_or_default()
    ));
    log.note(&format!(
        "launch pane:\n{}",
        tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane])
    ));
    assert!(
        std::fs::metadata(&first_done).is_ok(),
        "the launch never probed the agent's version, so the test proves nothing (see {})",
        log.path().display()
    );
    assert!(
        agent_started,
        "the agent did not start within {AGENT_START_BUDGET:?} while its first --version took \
         {FIRST_VERSION_DELAY_SECS}s (see {})",
        log.path().display()
    );
}
