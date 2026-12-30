// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M4 launch-level test of custom subagents
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Subagents.md`).
//!
//! The real `ah` binary runs against a real git repository and a real
//! `AH_HOME`, with the user's `[agent-config]` in `$AH_HOME/config.toml`.
//!
//! The agent is a stand-in shell script pinned through the production
//! `AH_<AGENT>_BINARY` seam. That is the one substitution, and it is
//! justified: what is under test is what Agent Harbor names on the command
//! line and writes and removes around the agent's lifetime, which the
//! stand-in observes from inside the launch (its argv and the files in its
//! home) without an LLM, credentials or network. That the installed agents
//! then offer the subagent with the requested tools is the plan's SAC-M4
//! measurement and SAC-M8's matrix.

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

const SUITE: &str = "agent-config-sac-m4";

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

const CONFIG: &str = r#"
[agent-config.subagents.explorer]
description = "Explores the code base"
prompt = "You explore. Never change anything."
tools = ["read", "search"]
required = true
"#;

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
    /// writes its argv, the subagent definitions in its home and the files
    /// under each `--add-dir` directory to `observed`.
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
    if [ "$prev" = "--add-dir" ] && [ -d "$a" ]; then
      find "$a" -type f | sort | while read -r f; do echo "file=$f"; cat "$f"; done
    fi
    prev=$a
  done
  d="$HOME/.gemini/agents"
  [ -d "$d" ] && find "$d" -type f | sort | while read -r f; do echo "file=$f"; cat "$f"; done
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
            .arg("explore the code")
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

/// A configured subagent reaches the launched agent: Claude Code is named it
/// in one `--agents '<json>'` argument with exactly the requested tools
/// (delivery rule 1, nothing written), and Gemini CLI finds its definition in
/// the session's managed home while it runs (rule 2), removed at teardown.
/// `required = true` holds because both deliver it.
#[test]
fn sac_m4_subagent_reaches_the_launched_agent() {
    let mut log = FailureLog::new(SUITE, "subagent-reaches-the-launched-agent");
    let fixture = Fixture::new(CONFIG);

    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &mut log,
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "ah claude failed:\n{stderr}");
    let json = seen
        .lines()
        .skip_while(|line| *line != "arg=--agents")
        .nth(1)
        .and_then(|line| line.strip_prefix("arg="))
        .unwrap_or_else(|| panic!("the launch passes --agents and its value:\n{seen}"));
    let agents: serde_json::Value = serde_json::from_str(json).expect("the --agents JSON");
    assert_eq!(
        agents["explorer"]["tools"],
        serde_json::json!(["Read", "Grep", "Glob"]),
        "{agents}"
    );
    assert!(
        stderr.contains("subagent explorer") && stderr.contains("delivered"),
        "{stderr}"
    );
    assert!(
        !fixture.developer_home.join(".claude").exists(),
        "the user's own Claude configuration is not written"
    );

    let (out, seen) = fixture.launch("gemini", "AH_GEMINI_BINARY", "0.68.0", &mut log);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "ah gemini failed:\n{stderr}");
    let delivered = fixture.ah_home.join("agents/gemini/.gemini/agents/explorer.md");
    assert!(
        seen.contains(&format!("file={}", delivered.display())),
        "the managed home holds the subagent while the agent runs:\n{seen}"
    );
    assert!(
        seen.contains("- read_file") && !seen.contains("run_shell_command"),
        "only the requested tools are listed:\n{seen}"
    );
    assert!(!delivered.exists(), "teardown removes the definition");
    assert!(
        !fixture.developer_home.join(".gemini").exists(),
        "the user's own Gemini configuration is not written"
    );
}

const TIERS_CONFIG: &str = r#"
[agent-config.subagents.scout]
description = "Finds things fast"
prompt = "You find things."
model = "fast"

[agent-config.commands.review]
description = "Review the change"
prompt = "Review $ARGUMENTS"
model = "strongest"
subagent = "scout"
"#;

/// The model tiers that ship in ah-lib (its world data since SAC-M14) reach
/// the launched agent with no `model-tiers` configured: the one resolver
/// reads Anthropic's provider catalog through the launch's ah-lib chain,
/// limited to Claude Code 2.1.322's catalog, and gives its subagent `haiku`
/// and its command `opus`; the command runs in its subagent (`context: fork`,
/// `agent`). The report names the world-data tier model and what used it.
#[test]
fn sac_m4_shipped_model_tiers_reach_the_launched_agent() {
    let mut log = FailureLog::new(SUITE, "shipped-model-tiers-reach-the-launched-agent");
    let fixture = Fixture::new(TIERS_CONFIG);

    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &mut log,
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "ah claude failed:\n{stderr}");
    let json = seen
        .lines()
        .skip_while(|line| *line != "arg=--agents")
        .nth(1)
        .and_then(|line| line.strip_prefix("arg="))
        .unwrap_or_else(|| panic!("the launch passes --agents and its value:\n{seen}"));
    let agents: serde_json::Value = serde_json::from_str(json).expect("the --agents JSON");
    assert_eq!(agents["scout"]["model"], "haiku", "{agents}");
    assert!(
        seen.contains("model: opus\ncontext: fork\nagent: scout\n"),
        "the command file carries the shipped `strongest` model and its subagent:\n{seen}"
    );
    assert!(
        stderr.contains("model-tiers.fast.claude")
            && stderr.contains("`haiku` for subagent scout")
            && stderr.contains("`opus` for command /review"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("model-tiers.fast.gemini"),
        "an unused shipped value is not reported:\n{stderr}"
    );
    assert!(
        stderr.contains("world data ah-lib://world-data/providers/anthropic.toml")
            && stderr.contains("anthropic's `fast` tier as of"),
        "the report names the world data the tier came from:\n{stderr}"
    );
}
