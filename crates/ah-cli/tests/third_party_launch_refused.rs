// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This release starts no session under a third-party grant
//! (`specs/Sandbox-Profiles.md` § "Third-party grants in this release";
//! `ah_config_types::third_party_launch`), through the real `ah` binary:
//!
//! - `a_launch_under_a_third_party_grant_is_refused_by_the_profile_it_needs`:
//!   `ah agent start` with `AH_THIRD_PARTY_GRANT` is refused, naming
//!   `third_party_native_minimal_v1`, and the agent never starts. Every launch
//!   a server, a schedule, a fork or a resume hands to `ah agent start` meets
//!   the same refusal.
//! - `a_launch_that_names_a_third_party_profile_is_refused_by_that_name`:
//!   without a grant, a launch is refused by the name it gives: a flag
//!   (`--sandbox-profile`), the environment (`AH_SANDBOX_PROFILE`) or a
//!   setting (a user configuration that names the profile, even when a flag
//!   selects another).
//! - `a_recorded_launch_under_a_third_party_grant_is_refused`: `ah agent
//!   record`, which `ah session resume --agent` / `--native` run, is refused
//!   under the grant before its command starts.
//!
//! Each has its control: the same launch without the grant or the name starts
//! the stand-in agent.
//!
//! The agent is a shell script behind the production `AH_CLAUDE_BINARY` seam,
//! as in `session_registration_launch`: it records that it started and exits.
//! No model, credential or network is involved. Each test writes one log
//! under `target/test-logs/third-party-launch-refused/` and names it on
//! failure.

#![cfg(target_os = "linux")]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_process_output::ReliableOutput;
use failure_log::FailureLog;
use private_daemon::PrivateDaemon;

const SUITE: &str = "third-party-launch-refused";

/// The refusal for the session profile a grant needs.
const REFUSED_V1: &str = "third_party_launch_refused: third_party_native_minimal_v1: this \
                          release can't start a session under a third-party grant.";
/// The refusal for the approved-call profile.
const REFUSED_V2: &str = "third_party_launch_refused: third_party_native_minimal_v2: this \
                          release can't start a session under a third-party grant.";

/// One isolated machine: an `AH_HOME` with its daemon, a git checkout with no
/// configuration of its own, and the stand-in agent.
struct Machine {
    tmp: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
    /// The stand-in agent writes this when it starts.
    started: PathBuf,
    agent: PathBuf,
    daemon: PrivateDaemon,
}

/// A launch's output, and whether the stand-in agent started.
struct Launched {
    output: Output,
    agent_started: bool,
}

impl Launched {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }
}

impl Machine {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("tpl").tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        init_repo(&repo);
        let home = root.join("h");
        std::fs::create_dir_all(&home).expect("create AH_HOME");
        let started = root.join("started");
        let agent = root.join("bin").join("claude");
        std::fs::create_dir_all(agent.parent().expect("bin dir")).expect("create bin dir");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 echo started >> '{started}'\n\
                 exit 0\n",
                started = started.display(),
            ),
        )
        .expect("write the stand-in agent");
        let daemon = PrivateDaemon::new(&home);
        Self {
            tmp,
            repo,
            home,
            started,
            agent,
            daemon,
        }
    }

    /// The user configuration of this machine's `AH_HOME`.
    fn write_user_config(&self, text: &str) {
        std::fs::write(self.home.join("config.toml"), text).expect("write the user configuration");
    }

    /// `ah` with `args`, as a person runs it on this machine: `grant` sets the
    /// third-party grant marker, `env` adds variables; the marker and
    /// `AH_SANDBOX_PROFILE` are otherwise removed, so the ambient environment
    /// decides nothing.
    fn run(
        &self,
        args: &[&str],
        grant: bool,
        env: &[(&str, &str)],
        log: &mut FailureLog,
        label: &str,
    ) -> Launched {
        let _ = std::fs::remove_file(&self.started);
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("AH_CLAUDE_BINARY", &self.agent)
            .env("HOME", self.tmp.path())
            .env("XDG_CONFIG_HOME", self.tmp.path().join("xdg-config"))
            .env("XDG_DATA_HOME", self.tmp.path().join("xdg-data"))
            .env("XDG_CACHE_HOME", self.tmp.path().join("xdg-cache"))
            // A stand-in key: the stand-in agent never calls a provider, but
            // a non-interactive Claude launch refuses to start without one.
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "error")
            .env_remove("AH_SANDBOX_PROFILE")
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_DETACHED_CHILD")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_RECORD_OUT_FILE")
            .env_remove("IN_AGENT_SHELL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if grant {
            command.env("AH_THIRD_PARTY_GRANT", "1");
        } else {
            command.env_remove("AH_THIRD_PARTY_GRANT");
        }
        for (key, value) in env {
            command.env(key, value);
        }
        self.daemon.configure(&mut command);
        let output = command.reliable_output().expect("run ah");
        log.output(label, &output);
        Launched {
            output,
            agent_started: self.started.exists(),
        }
    }

    /// `ah agent start` of the stand-in agent, with `extra` flags.
    fn start(
        &self,
        extra: &[&str],
        grant: bool,
        env: &[(&str, &str)],
        log: &mut FailureLog,
        label: &str,
    ) -> Launched {
        let cwd = self.repo.display().to_string();
        let mut args = vec!["agent", "start", "--agent", "claude", "--non-interactive"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&[
            "--working-copy",
            "in-place",
            "--prompt",
            "say something",
            "--cwd",
            cwd.as_str(),
        ]);
        self.run(&args, grant, env, log, label)
    }

    /// `ah agent record` of the stand-in agent, as `ah session resume
    /// --agent` / `--native` runs it.
    fn record(&self, grant: bool, log: &mut FailureLog, label: &str) -> Launched {
        let out = self.tmp.path().join(format!("{label}.ahr").replace(' ', "-"));
        let out = out.display().to_string();
        let agent = self.agent.display().to_string();
        let session = uuid::Uuid::new_v4().to_string();
        self.run(
            &[
                "agent",
                "record",
                "--headless",
                "--session-id",
                session.as_str(),
                "--out-file",
                out.as_str(),
                "--",
                agent.as_str(),
                "-p",
                "go",
            ],
            grant,
            &[],
            log,
            label,
        )
    }
}

fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "-b", "main", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

/// Where the failing test's log is, for an assertion message.
fn logged(log: &FailureLog) -> String {
    format!("log: {}", log.path().display())
}

/// The launch was refused with `refusal` and its agent never started.
fn assert_refused(launched: &Launched, refusal: &str, log: &FailureLog, what: &str) {
    let text = launched.stderr();
    assert!(
        text.contains(refusal),
        "{what}: the refusal names the profile in one sentence: {text}; {}",
        logged(log)
    );
    assert!(
        !launched.output.status.success() && !launched.agent_started,
        "{what}: the launch succeeded or its agent started; {}",
        logged(log)
    );
}

/// The control: the launch starts the stand-in agent, refused by nothing of
/// this module.
fn assert_started(launched: &Launched, log: &FailureLog, what: &str) {
    assert!(
        launched.agent_started && !launched.stderr().contains("third_party_launch_refused"),
        "{what}: without a grant or a third-party profile the agent starts: {}; {}",
        launched.stderr(),
        logged(log)
    );
}

#[test]
fn a_launch_under_a_third_party_grant_is_refused_by_the_profile_it_needs() {
    let mut log = FailureLog::new(SUITE, "launch-under-a-grant");
    let machine = Machine::new();

    let refused = machine.start(&[], true, &[], &mut log, "under a grant");
    assert_refused(&refused, REFUSED_V1, &log, "under a grant");
    // Nothing points at a way to switch it back on.
    assert!(
        !refused.stderr().contains("--explain-security"),
        "the refusal offers nothing else: {}; {}",
        refused.stderr(),
        logged(&log)
    );
    let unsandboxed = machine.start(
        &["--no-sandbox", "--no-monitoring"],
        true,
        &[],
        &mut log,
        "under a grant, --no-sandbox",
    );
    assert_refused(
        &unsandboxed,
        REFUSED_V1,
        &log,
        "under a grant, --no-sandbox",
    );

    let control = machine.start(
        &["--no-sandbox", "--no-monitoring"],
        false,
        &[],
        &mut log,
        "no grant",
    );
    assert_started(&control, &log, "no grant");
}

#[test]
fn a_launch_that_names_a_third_party_profile_is_refused_by_that_name() {
    let mut log = FailureLog::new(SUITE, "launch-naming-a-profile");
    let machine = Machine::new();

    let flag = machine.start(
        &[
            "--no-monitoring",
            "--sandbox-profile",
            "third_party_native_minimal_v1",
        ],
        false,
        &[],
        &mut log,
        "flag names v1",
    );
    assert_refused(&flag, REFUSED_V1, &log, "--sandbox-profile");

    let environment = machine.start(
        &["--no-monitoring"],
        false,
        &[("AH_SANDBOX_PROFILE", "third_party_native_minimal_v2")],
        &mut log,
        "environment names v2",
    );
    assert_refused(&environment, REFUSED_V2, &log, "AH_SANDBOX_PROFILE");

    // A setting names it; the flag selects another profile, and the launch is
    // refused all the same.
    machine.write_user_config("[sandbox]\nprofile = \"third_party_native_minimal_v2\"\n");
    let setting = machine.start(
        &["--no-sandbox", "--no-monitoring"],
        false,
        &[],
        &mut log,
        "setting names v2",
    );
    assert_refused(&setting, REFUSED_V2, &log, "sandbox.profile");

    machine.write_user_config("");
    let control = machine.start(
        &["--no-sandbox", "--no-monitoring"],
        false,
        &[],
        &mut log,
        "no name",
    );
    assert_started(&control, &log, "no name");
}

#[test]
fn a_recorded_launch_under_a_third_party_grant_is_refused() {
    let mut log = FailureLog::new(SUITE, "record-under-a-grant");
    let machine = Machine::new();

    let refused = machine.record(true, &mut log, "record under a grant");
    let text = refused.stderr();
    assert!(
        text.contains(REFUSED_V1),
        "the recorder refuses under the grant, naming the profile: {text}; {}",
        logged(&log)
    );
    assert!(
        !refused.output.status.success() && !refused.agent_started,
        "the recorded command started under the grant; {}",
        logged(&log)
    );

    let control = machine.record(false, &mut log, "record without a grant");
    assert!(
        control.agent_started,
        "without a grant the recorder starts its command: {}; {}",
        control.stderr(),
        logged(&log)
    );
}
