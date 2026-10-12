// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An interactive `ah <agent> --detach` launch — no `--no-viewer`, no
//! `--non-interactive` — runs its agent instead of dying in the detached child.
//!
//! The session viewer overlay is on by default for an interactive launch
//! (`specs/Composable-Branch-Agent-Workflow.md` § "`ah claude`, `ah codex` …"),
//! and it needs a terminal to draw on. A detached child has none by
//! construction: it is spawned under `setsid` with null stdio
//! (`crates/ah-cli/src/detach.rs`). Before the fix the child asked the recorder
//! for the viewer anyway and died in `terminal::setup_terminal` with
//! `Failed to setup terminal: No such device or address (os error 6)`, while
//! the launcher had already printed the session's coordinates and returned 0 —
//! so the only trace was the detached run's log.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam, so there is no real LLM, no credentials and no
//! network. It proves it ran by writing a marker file, which is a statement
//! about the agent having started rather than about the launcher's exit code.
//! The launch gets a daemon of its own (`common/private_daemon.rs`), because a
//! detached launch registers its session with the local daemon first.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::{INHERITED_DAEMON_ENDPOINTS, PrivateDaemon};

/// Write a stand-in for the `claude` CLI: it answers `--version` (the
/// agent-catalog probe) and otherwise records that it ran and exits.
fn write_fake_claude(dir: &Path, marker: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create bin dir");
    let path = dir.join("claude");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in\n\
             --version) echo '1.2.3 (Claude Code)'; exit 0 ;;\n\
             esac\n\
             echo ran > '{}'\n\
             exit 0\n",
            marker.display()
        ),
    )
    .expect("write fake agent");
    let mut perms = std::fs::metadata(&path).expect("stat").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&path, perms).expect("chmod");
    path
}

/// An initialized git checkout for the launch's `--cwd`.
fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

/// Every `detached-run.log` under `runs_dir`.
fn detached_logs(runs_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(runs_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("detached-run.log"))
        .filter(|log| log.is_file())
        .collect()
}

/// Paths and sizes of the logs a failure should be read from, rather than
/// their contents — the test-writing guideline in `AGENTS.md`.
fn log_pointers(logs: &[PathBuf]) -> String {
    logs.iter()
        .map(|log| {
            let size = std::fs::metadata(log).map(|meta| meta.len()).unwrap_or(0);
            format!("  {} ({size} bytes)", log.display())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `ah claude --detach --prompt-file <p>` with the default viewer starts the
/// agent in the detached child.
///
/// Fails before the fix: the child dies in `setup_terminal` with `ENXIO` and
/// the marker is never written.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn an_interactive_detached_launch_runs_its_agent_without_a_terminal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let home = tmp.path().join("ah-home");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    // Empty, so the launch cannot inherit the developer's configuration.
    std::fs::write(home.join("config.toml"), "").expect("write an empty config");
    let runs_dir = tmp.path().join("detached-runs");
    let marker = tmp.path().join("agent-ran");
    let fake = write_fake_claude(&tmp.path().join("bin"), &marker);
    let prompt = tmp.path().join("p.md");
    std::fs::write(&prompt, "say something\n").expect("write prompt");
    let daemon = PrivateDaemon::new(&home);

    // Deliberately neither `--no-viewer` nor `--non-interactive`: the default
    // viewer is the subject.
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args([
            "claude",
            "--detach",
            "--no-monitoring",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ])
        .arg("--cwd")
        .arg(&repo)
        .arg("--prompt-file")
        .arg(&prompt)
        .current_dir(&repo)
        .env("AH_CLAUDE_BINARY", &fake)
        .env("AH_DETACHED_RUNS_DIR", &runs_dir)
        .env("AH_LOG_LEVEL", "error")
        .env_remove("AH_DETACHED_CHILD")
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_RECORD_OUT_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in INHERITED_DAEMON_ENDPOINTS {
        command.env_remove(name);
    }
    daemon.configure(&mut command);

    let output = command.output().expect("run ah claude --detach");
    assert!(
        output.status.success(),
        "the launcher itself failed; status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let any_log_contains = |needle: &str| {
        detached_logs(&runs_dir)
            .iter()
            .any(|log| std::fs::read_to_string(log).is_ok_and(|text| text.contains(needle)))
    };
    // Stop early on a failure as well as on success: a dying child reports
    // `Error: …` within a second, and waiting out the deadline only delays the
    // report.
    let deadline = Instant::now() + Duration::from_secs(120);
    while !marker.exists() && !any_log_contains("Error: ") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }

    let logs = detached_logs(&runs_dir);
    let viewer_died = any_log_contains("Failed to setup terminal");
    assert!(
        !viewer_died,
        "the detached child tried to start the session viewer without a terminal; logs:\n{}",
        log_pointers(&logs),
    );
    assert!(
        marker.exists(),
        "the detached agent did not run; launcher stdout:\n{}\nlogs:\n{}\ndaemon log: {}",
        String::from_utf8_lossy(&output.stdout),
        log_pointers(&logs),
        daemon.log_file().display(),
    );
}
