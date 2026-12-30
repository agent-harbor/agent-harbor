// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M6 launch-level tests of permission rules and the approval mode
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Permissions.md`).
//!
//! The real `ah` binary runs against a real git repository and a real
//! `AH_HOME`, with the user's `[agent-config]` in `$AH_HOME/config.toml`.
//!
//! The agent is a stand-in shell script pinned through the production
//! `AH_<AGENT>_BINARY` seam. That is the one substitution, and it is
//! justified: what is under test is what Agent Harbor names on the command
//! line and writes around the agent's lifetime, and whether it refuses to
//! start the agent at all, which the stand-in observes from inside the launch
//! (its argv and the files its arguments name) without an LLM, credentials or
//! network. That the installed agents enforce the delivered rules is the
//! plan's SAC-M6 measurement.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/own_home.rs"]
mod own_home;

const SUITE: &str = "agent-config-sac-m6";

/// The runner's own variables that would steer the launch elsewhere.
const AMBIENT: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "CLAUDE_CONFIG_DIR",
    "GEMINI_CLI_HOME",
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
    "AH_SESSION_ID",
    "AH_RECORDINGS_DIR",
    "ANTHROPIC_BASE_URL",
    "GOOGLE_GEMINI_BASE_URL",
];

struct Fixture {
    _root: TempDir,
    base: PathBuf,
    developer_home: PathBuf,
    ah_home: PathBuf,
    repo: PathBuf,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

impl Fixture {
    fn new(config: &str) -> Self {
        let root = TempDir::new().expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let developer_home = base.join("developer-home");
        let ah_home = base.join("ah-home");
        let repo = base.join("repo");
        for dir in [&developer_home, &ah_home, &repo] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        std::fs::write(ah_home.join("config.toml"), config).expect("user config");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "scratch\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        Self {
            _root: root,
            base,
            developer_home,
            ah_home,
            repo,
        }
    }

    /// A stand-in agent that answers `--version` with `version` and otherwise
    /// writes its argv, and the files in each directory named by `--policy`,
    /// to `observed`.
    fn fake_agent(&self, name: &str, version: &str, observed: &Path) -> PathBuf {
        let script = self.base.join(name);
        ah_test_process_tree::write_executable(
            &script,
            format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '{version}'; exit 0; fi
{{
  prev=
  for a in "$@"; do
    echo "arg=$a"
    if [ "$prev" = "--policy" ] && [ -d "$a" ]; then
      find "$a" -type f | sort | while read -r f; do echo "file=$f"; cat "$f"; done
    fi
    prev=$a
  done
}} > "{}" 2>&1
exit 0
"#,
                observed.display()
            ),
        )
        .expect("write the fake agent");
        script
    }

    fn launch(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        log: &mut FailureLog,
    ) -> (Output, String) {
        let observed = self.base.join(format!("observed-{launcher}.txt"));
        let agent = self.fake_agent(&format!("fake-{launcher}"), version, &observed);
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for name in AMBIENT {
            command.env_remove(name);
        }
        own_home::use_home(&mut command, &self.developer_home);
        command
            .arg(launcher)
            .args([
                "--no-record",
                "--non-interactive",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--fs-snapshots",
                "disable",
                "--show-agent-config",
            ])
            .arg("--cwd")
            .arg(&self.repo)
            .arg("push the branch")
            .current_dir(&self.repo)
            .env("AH_HOME", &self.ah_home)
            .env("AH_CACHE_HOME", self.ah_home.join("cache"))
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.db"))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("GEMINI_API_KEY", "not-a-real-key")
            .env(binary_env, &agent)
            .env("AH_LOG_LEVEL", "error");
        let out = command.reliable_output().expect("run ah");
        log.output(&format!("ah {launcher}"), &out);
        let seen = std::fs::read_to_string(&observed).unwrap_or_default();
        log.note(&format!("observed by the agent:\n{seen}"));
        (out, seen)
    }
}

/// The value following `flag` in the observed argv. A value may span lines
/// (the pretty-printed `--settings` document): it runs to the next `arg=`.
fn value_after(seen: &str, flag: &str) -> Option<String> {
    let mut lines = seen.lines().skip_while(|line| *line != format!("arg={flag}")).skip(1);
    let mut value = lines.next()?.strip_prefix("arg=")?.to_string();
    for line in lines.take_while(|line| !line.starts_with("arg=") && !line.starts_with("file=")) {
        value.push('\n');
        value.push_str(line);
    }
    Some(value)
}

/// With `strict = true`, a `deny` rule the launched agent cannot express
/// (Gemini CLI's path rules are not established) fails the launch before the
/// agent starts, printing the report with the weakening; nothing is
/// delivered.
#[test]
fn sac_m6_strict_weakening_fails_launch() {
    let mut log = FailureLog::new(SUITE, "strict-weakening-fails-launch");
    let fixture = Fixture::new(
        r#"
[agent-config.permissions]
deny = ["read(**/.env)", "shell(git push*)"]
strict = true
"#,
    );
    let (out, seen) = fixture.launch("gemini", "AH_GEMINI_BINARY", "0.68.0", &mut log);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "the launch must fail:\n{stderr}");
    assert!(seen.is_empty(), "the agent never started:\n{seen}");
    assert!(
        stderr.contains("permission deny read(**/.env)") && stderr.contains("weakening:"),
        "the report names the weakening:\n{stderr}"
    );
    assert!(stderr.contains("refusing to launch"), "{stderr}");
    assert!(
        !fixture.ah_home.join("agent-config/sessions").exists()
            || std::fs::read_dir(fixture.ah_home.join("agent-config/sessions"))
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(true),
        "nothing was delivered"
    );

    // Not strict: the same rules launch, the expressible one delivered and
    // the other reported as a weakening.
    std::fs::write(
        fixture.ah_home.join("config.toml"),
        "[agent-config.permissions]\ndeny = [\"read(**/.env)\", \"shell(git push*)\"]\n",
    )
    .unwrap();
    let (out, seen) = fixture.launch("gemini", "AH_GEMINI_BINARY", "0.68.0", &mut log);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "ah gemini failed:\n{stderr}");
    assert!(stderr.contains("weakening:"), "{stderr}");
    assert!(
        seen.contains("commandRegex = \"git push\"\ndecision = \"deny\""),
        "the policy file is named by --policy while the agent runs:\n{seen}"
    );
    assert_eq!(
        value_after(&seen, "--approval-mode").as_deref(),
        Some("yolo"),
        "no approval-mode is configured, so the launcher's yolo stays:\n{seen}"
    );
    let policy_dir = value_after(&seen, "--policy").expect("--policy names the session directory");
    assert!(
        !Path::new(&policy_dir).exists(),
        "teardown removes the policy directory"
    );
}

/// A configured `deny` and `approval-mode` reach Claude Code for this process
/// only: the rule in the process `--settings` document, `--permission-mode
/// manual` in place of `--dangerously-skip-permissions`; the user's own
/// Claude Code configuration is not written. A `deny` alone, which plans no
/// launch argument and no file, reaches it too, beside the launcher's own
/// `--dangerously-skip-permissions`.
#[test]
fn sac_m6_rules_and_mode_reach_the_launched_agent() {
    let mut log = FailureLog::new(SUITE, "rules-and-mode-reach-the-launched-agent");
    let fixture = Fixture::new(
        r#"
[agent-config.permissions]
deny = ["shell(git push*)"]
approval-mode = "ask"
"#,
    );
    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &mut log,
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "ah claude failed:\n{stderr}");
    let settings = value_after(&seen, "--settings")
        .unwrap_or_else(|| panic!("the launch passes --settings:\n{seen}"));
    let settings: serde_json::Value = serde_json::from_str(&settings).expect("--settings JSON");
    assert_eq!(
        settings["permissions"]["deny"],
        serde_json::json!(["Bash(git push*)"]),
        "{settings}"
    );
    assert_eq!(
        value_after(&seen, "--permission-mode").as_deref(),
        Some("manual"),
        "{seen}"
    );
    assert!(
        !seen.contains("arg=--dangerously-skip-permissions"),
        "the configured mode replaces the unattended flag:\n{seen}"
    );
    assert!(
        stderr.contains("permission approval-mode ask") && stderr.contains("replaces"),
        "{stderr}"
    );
    assert!(
        !fixture.developer_home.join(".claude").exists(),
        "the user's own Claude configuration is not written"
    );

    // A `deny` alone (no mode, so no launch argument and no file) still
    // reaches the agent, and the launcher's unattended flag stays.
    std::fs::write(
        fixture.ah_home.join("config.toml"),
        "[agent-config.permissions]\ndeny = [\"shell(git push*)\"]\n",
    )
    .unwrap();
    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &mut log,
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "ah claude failed:\n{stderr}");
    let settings = value_after(&seen, "--settings")
        .unwrap_or_else(|| panic!("the launch passes --settings:\n{seen}"));
    let settings: serde_json::Value = serde_json::from_str(&settings).expect("--settings JSON");
    assert_eq!(
        settings["permissions"]["deny"],
        serde_json::json!(["Bash(git push*)"]),
        "{settings}"
    );
    assert!(
        seen.contains("arg=--dangerously-skip-permissions")
            && !seen.contains("arg=--permission-mode"),
        "with no approval-mode the launcher's flag stays:\n{seen}"
    );
}
