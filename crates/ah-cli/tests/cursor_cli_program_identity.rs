// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cursor` and `ah agent start --agent cursor-cli` start Cursor CLI only
//! when the program behind `cursor-agent` answers as Cursor CLI
//! (`specs/3rd-Party-Agents/Cursor-CLI.md` § "Which program answers as
//! `cursor-agent`").
//!
//! Mocks, and why: the program is a shell script named `cursor-agent`, named
//! through the production `AH_CURSOR_BINARY` seam, that answers as the Grok
//! package's `cursor-agent` does (`grok 2.0.25 (…)`) and appends each
//! invocation's arguments and Cursor variables to a log. Neither agent can
//! be installed on CI. The `ah` binary, its launch paths and the sandbox are
//! real. No network, no real login: every key is made up.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "cursor-cli-program-identity";

/// What the Grok package's `cursor-agent` answers to `--version`.
const GROK_ANSWER: &str = "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]";
/// A made-up key: the caller's exported Cursor key.
const CALLER_KEY: &str = "fake-caller-cursor-key";
/// A made-up key: the launch's own key.
const LAUNCH_KEY: &str = "fake-launch-cursor-key";

/// The one line a refused program may log: the version probe, without a
/// Cursor credential.
const VERSION_PROBE_ONLY: &str = "--version key= token=";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Variables of the test runner's own environment that would decide the
/// answer: an ambient branch or server, or a Cursor login.
const AMBIENT: &[&str] = &[
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "CURSOR_API_ENDPOINT",
    "IN_AGENT_SHELL",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_PROVIDER",
    "AH_BRANCH_TASK_ID",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "_AH_TEST_HOME",
];

fn insulate(command: &mut Command) {
    for name in AMBIENT {
        command.env_remove(name);
    }
}

/// The Grok package's `cursor-agent`, as far as a launch can tell.
fn fake_grok_named_cursor_agent(dir: &Path, log: &Path) -> PathBuf {
    let script = dir.join("cursor-agent");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\n\
             printf '%s key=%s token=%s\\n' \"$*\" \"${{CURSOR_API_KEY:-}}\" \
             \"${{CURSOR_AUTH_TOKEN:-}}\" >> \"{}\"\n\
             echo '{GROK_ANSWER}'\n\
             exit 0\n",
            log.display()
        ),
    )
    .expect("write the fake program");
    script
}

/// A repository at `path`, made by a `git` that reads only the fixture's
/// `home`: none of the caller's global or system git configuration.
fn init_git_repo(path: &Path, home: &Path) {
    std::fs::create_dir_all(path).expect("create repo");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(path)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // Run from a git hook, the caller's repository is not this one.
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .reliable_output()
            .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", path.display()));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "scratch\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

/// A scratch home, Agent Harbor home and repository, and the fake program.
struct Fixture {
    _root: TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    repo: PathBuf,
    program: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let home = base.join("home");
        let ah_home = base.join("ah-home");
        let repo = base.join("repo");
        for dir in [&home, &ah_home] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
        init_git_repo(&repo, &home);
        let log = base.join("invocations.log");
        let program = fake_grok_named_cursor_agent(&base, &log);
        Self {
            _root: root,
            home,
            ah_home,
            repo,
            program,
            log,
        }
    }

    /// `ah <args>` in the repository, with the caller's exported Cursor key.
    fn ah(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ah_bin());
        insulate(&mut command);
        command
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_CACHE_HOME", self.ah_home.join("cache"))
            .env("AH_CURSOR_BINARY", &self.program)
            .env("CURSOR_API_KEY", CALLER_KEY)
            .env("AH_LOG_LEVEL", "error");
        command
    }

    /// The launch was refused with a text naming the program and its answer,
    /// and the program got nothing but the version probe.
    fn assert_refused(&self, label: &str, out: &Output, log: &mut FailureLog) {
        log.output(label, out);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let seen = std::fs::read_to_string(&self.log).unwrap_or_default();
        log.note(&format!("program invocations:\n{seen}"));
        assert!(
            !out.status.success(),
            "{label}: the launch must fail:\n{stderr}"
        );
        assert!(
            stderr.contains("does not answer as Cursor CLI")
                && stderr.contains(GROK_ANSWER)
                && stderr.contains(&self.program.display().to_string()),
            "{label}: the refusal names the program and what it answered:\n{stderr}"
        );
        assert!(
            !seen.is_empty(),
            "{label}: the program was never asked for its version"
        );
        for line in seen.lines() {
            assert_eq!(
                line, VERSION_PROBE_ONLY,
                "{label}: a program that does not answer as Cursor CLI got more than the version probe:\n{seen}"
            );
        }
    }
}

/// `ah cursor --no-sandbox`: refused before the program gets the launch.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn an_unsandboxed_cursor_launch_refuses_a_program_that_does_not_answer_as_cursor_cli() {
    let mut log = FailureLog::new(SUITE, "unsandboxed-direct-launch");
    let fixture = Fixture::new();
    let out = fixture
        .ah(&[
            "cursor",
            "--no-record",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "report your environment",
        ])
        .reliable_output()
        .expect("run ah cursor");
    fixture.assert_refused("ah cursor --no-sandbox", &out, &mut log);
}

/// `ah agent start --agent cursor-cli --llm-api-key …`: a session launch is
/// refused before the program gets the launch's key.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_cursor_session_launch_refuses_a_program_that_does_not_answer_as_cursor_cli() {
    let mut log = FailureLog::new(SUITE, "session-launch");
    let fixture = Fixture::new();
    let out = fixture
        .ah(&[
            "agent",
            "start",
            "--agent",
            "cursor-cli",
            "--no-record",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--llm-api-key",
            LAUNCH_KEY,
            "--prompt",
            "report your environment",
        ])
        .reliable_output()
        .expect("run ah agent start");
    fixture.assert_refused("ah agent start --agent cursor-cli", &out, &mut log);
}

/// Whether `ah sandbox` can run here (it needs user namespaces and a delegated
/// cgroup). Probed with the real tool.
fn sandbox_available() -> Result<(), String> {
    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    let scratch = tempfile::tempdir().map_err(|error| format!("scratch directory: {error}"))?;
    let out = command
        .args(["sandbox", "--", "true"])
        .current_dir(scratch.path())
        .env("AH_CACHE_HOME", scratch.path().join("cache"))
        .env("XDG_CACHE_HOME", scratch.path().join("cache"))
        .reliable_output()
        .map_err(|error| format!("`ah sandbox` cannot be run: {error}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .lines()
            .last()
            .unwrap_or_default()
            .to_string())
    }
}

/// `ah cursor` in the local sandbox (the default): refused the same way.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn a_sandboxed_cursor_launch_refuses_a_program_that_does_not_answer_as_cursor_cli() {
    if let Err(reason) = sandbox_available() {
        let reason = format!(
            "the local sandbox cannot start on this host ({reason}). Runs on a Linux host \
             with unprivileged user namespaces and a delegated cgroup."
        );
        ci_skip_tracker::skip_void!(reason.as_str());
    }
    let mut log = FailureLog::new(SUITE, "sandboxed-direct-launch");
    let fixture = Fixture::new();
    let out = fixture
        .ah(&[
            "cursor",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "report your environment",
        ])
        .reliable_output()
        .expect("run ah cursor");
    fixture.assert_refused("ah cursor (sandboxed)", &out, &mut log);
}

/// `ah agent models --agent acp --acp-agent-cmd '<cursor-agent> acp'`: the
/// model probe is not started for a program that answers as Grok, and the
/// listing reports why.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn the_acp_model_probe_skips_a_program_that_does_not_answer_as_cursor_cli() {
    let mut log = FailureLog::new(SUITE, "acp-model-probe");
    let fixture = Fixture::new();
    let acp_command = format!("{} acp", fixture.program.display());
    let out = fixture
        .ah(&[
            "agent",
            "models",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            &acp_command,
            "--output-format",
            "json",
        ])
        .reliable_output()
        .expect("run ah agent models");
    log.output("ah agent models", &out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let seen = std::fs::read_to_string(&fixture.log).unwrap_or_default();
    log.note(&format!("program invocations:\n{seen}"));
    assert!(
        stdout.contains("does not answer as Cursor CLI") && stdout.contains("grok 2.0.25"),
        "the listing says why no model was probed:\n{stdout}"
    );
    assert!(
        !seen.is_empty(),
        "the program was never asked for its version"
    );
    for line in seen.lines() {
        assert_eq!(
            line, VERSION_PROBE_ONLY,
            "the model probe started a program that does not answer as Cursor CLI:\n{seen}"
        );
    }
}
