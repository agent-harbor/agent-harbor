// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! An `ah claude` wrapper over its memory cap stops itself cleanly: it asks
//! the agent to stop (`SIGTERM`), keeps recording until the agent is gone,
//! and exits (specs/Process-Memory-Bounds.md, PMB-AREQ2 and PMB-AREQ3).
//!
//! The recorder's cap is set below what any `ah` process needs
//! (`AH_MEMORY_CAP_AGENT_RECORDER=1MiB`, every other process uncapped), so
//! the guard trips at its first check, once the agent is running, without the
//! test having to make the recorder leak. The guard asks for the stop only
//! once the recorder handles `SIGTERM`, so the stop goes through the
//! recorder's own `SIGTERM` path, which stops the agent with `SIGTERM`: only
//! that path signals the agent here (the `--no-record` launcher is uncapped).
//! A recorder without a guard runs until the test's deadline and fails it.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. On `SIGTERM`
//! it prints a farewell line and exits; the test requires that line in the
//! recording, which shows the recording kept everything up to the exit.
//! Tmux runs on a private server (`common/private_tmux.rs`) with `TMUX` unset
//! and the launch gets an isolated `AH_HOME` and `HOME`, so the host's daemon
//! and sessions are never touched.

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

const SUITE: &str = "memory-cap-wrapper-exit";

/// How often the recorder's guard checks. Its first check comes one interval
/// after start, when the stand-in agent (which starts in a few seconds) is
/// running; the test fails, saying so, if it is not.
const GUARD_INTERVAL: Duration = Duration::from_secs(15);

/// How long the wrapper may take to stop itself: start-up, one guard
/// interval, and the agent's clean stop, with room for a loaded host.
const STOP_BUDGET: Duration = Duration::from_secs(120);

/// The line the stand-in agent prints when it is asked to stop.
const FAREWELL: &str = "stand-in agent received SIGTERM";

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

/// Kills the stand-in agent and stops the runner unit named after its
/// session, however the test ends.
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

/// `text` without its ANSI escape sequences (`ESC [` … final byte): the log
/// file styles field names.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Every `.ahr` recording under `dir`.
fn recordings_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "ahr") {
                found.push(path);
            }
        }
    }
    found
}

/// The terminal output a recording holds.
fn recorded_output(path: &Path) -> String {
    let Ok(mut reader) = ah_recorder::reader::AhrReader::new(path) else {
        return String::new();
    };
    let mut output = Vec::new();
    for event in reader.read_all_events().unwrap_or_default() {
        if let ah_recorder::AhrEvent::Data { data, .. } = event {
            output.extend_from_slice(&data);
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

#[test]
fn a_wrapper_over_its_memory_cap_stops_the_agent_and_exits_cleanly() {
    let mut log = FailureLog::new(SUITE, "wrapper-over-cap");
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

    let ah_log = base.join("ah.log");
    let pid_file = base.join("agent.pid");
    let session_file = base.join("agent.session");
    let term_file = base.join("agent.terminated");
    let agent = scripts.join("fake-claude");
    write_script(
        &agent,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
             echo \"$$\" > '{pid}'\n\
             echo \"$AH_SESSION_ID\" > '{session}'\n\
             trap 'echo \"{FAREWELL}\"; touch \"{term}\"; exit 0' TERM\n\
             i=0\n\
             while :; do i=$((i+1)); echo \"stand-in agent line $i\"; sleep 0.2; done\n",
            pid = pid_file.display(),
            session = session_file.display(),
            term = term_file.display(),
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
        ("AH_LOG_LEVEL", "info".to_string()),
        ("AH_LOG_FILE", ah_log.display().to_string()),
        // Only the recorder (the foreground `ah claude`) is capped: the
        // `--no-record` launcher it starts and any daemon it spawns are not,
        // so the stop the test sees can only be the recorder's own.
        ("AH_MEMORY_CAP", "off".to_string()),
        ("AH_MEMORY_CAP_AGENT_RECORDER", "1MiB".to_string()),
        // The first check comes one interval after start: late enough that
        // the agent is running, so the stop the test observes is the one a
        // recording session gets.
        (
            "AH_MEMORY_CAP_INTERVAL_MS",
            GUARD_INTERVAL.as_millis().to_string(),
        ),
    ] {
        prelude.push_str(&format!("export {name}={}\n", shell_quote(&value)));
    }
    let launch = scripts.join("launch.sh");
    write_script(
        &launch,
        &format!(
            "{prelude}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo}\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&ah_bin().display().to_string()),
        ),
    );

    let tmux_dir = TempDir::new().expect("tmux dir");
    let tmux = PrivateTmux::start(tmux_dir.path(), "memory-cap", "sleep 3600\n", 120, 40);
    tmux_out(&tmux, &["set-option", "-g", "remain-on-exit", "on"]);
    let started = Instant::now();
    let command = format!("sh {}", shell_quote(&launch.display().to_string()));
    let pane = tmux_out(
        &tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    );

    let mut exit_status = None;
    while started.elapsed() < STOP_BUDGET {
        let state = tmux_out(
            &tmux,
            &[
                "display-message",
                "-p",
                "-t",
                &pane,
                "#{pane_dead} #{pane_dead_status}",
            ],
        );
        if let Some(status) = state.strip_prefix("1 ") {
            exit_status = Some(status.trim().to_string());
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let agent_started = std::fs::read_to_string(&pid_file).is_ok_and(|pid| !pid.trim().is_empty());
    let recordings = recordings_under(&base);
    let output: String = recordings.iter().map(|path| recorded_output(path)).collect();
    log.note(&format!(
        "after {:?}: agent started {agent_started}, wrapper exit status {exit_status:?}, \
         recordings {recordings:?}",
        started.elapsed()
    ));
    log.note(&format!(
        "launch pane:\n{}",
        tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane])
    ));
    log.note(&format!("recorded output (last 2000 bytes):\n{}", {
        let tail = output.len().saturating_sub(2000);
        &output[output.floor_char_boundary(tail)..]
    }));

    let ah_log_text = strip_ansi(&std::fs::read_to_string(&ah_log).unwrap_or_default());
    // The temporary directory goes when the test ends; keep the lines that
    // tell what stopped the recorder.
    let relevant: Vec<&str> = ah_log_text
        .lines()
        .filter(|line| {
            line.contains("memory guard") || line.contains("SIGTERM") || line.contains("ERROR")
        })
        .collect();
    log.note(&format!(
        "ah log ({} bytes), relevant lines:\n{}",
        ah_log_text.len(),
        relevant.join("\n")
    ));

    assert!(
        agent_started,
        "the stand-in agent had not started when the recorder stopped (the guard's first check \
         comes {GUARD_INTERVAL:?} after start; see {})",
        log.path().display()
    );
    assert!(
        exit_status.is_some(),
        "the wrapper was still running {STOP_BUDGET:?} after start with a 1 MiB memory cap: \
         its memory guard did not stop it (see {})",
        log.path().display()
    );
    assert!(
        term_file.exists(),
        "the wrapper exited without asking the agent to stop with SIGTERM (see {})",
        log.path().display()
    );
    assert!(
        ah_log_text.contains("over its memory cap after shedding")
            && ah_log_text.contains("component=agent-recorder"),
        "the recorder's own guard asked it to stop (see {} and {})",
        log.path().display(),
        ah_log.display()
    );
    // A foreground recorder stopped by SIGTERM ends when its agent does and
    // exits with the agent's status: the stand-in's trap exits 0.
    assert_eq!(
        exit_status.as_deref(),
        Some("0"),
        "the wrapper exited cleanly once its agent had stopped (see {})",
        log.path().display()
    );
    assert!(
        output.contains("stand-in agent line") && output.contains(FAREWELL),
        "the recording holds the agent's output up to its exit, farewell included (see {})",
        log.path().display()
    );
}
