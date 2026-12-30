// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M7 launch-level tests of Shared Agent Configuration's session settings
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Session-Settings.md`).
//!
//! Each test runs the real `ah` binary against a real git repository and a real
//! `AH_HOME`, with the user's `[agent-config]` in `$AH_HOME/config.toml`.
//!
//! The agent is a stand-in shell script pinned through the production
//! `AH_<AGENT>_BINARY` seam. That is the one substitution, and it is
//! justified: what is under test is what Agent Harbor puts on the agent's
//! command line, in its environment and in its session files, and removes
//! after it exits, which the stand-in records from inside the launch without
//! an LLM, credentials or network. Whether a real agent then honours each
//! setting is measured on the installed agents (Session-Settings.md, native
//! forms) and is SAC-M8's matrix.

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

const SUITE: &str = "agent-config-sac-m7";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// The runner's own variables that would steer the launch elsewhere.
const AMBIENT: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "CLAUDE_CONFIG_DIR",
    "GEMINI_CLI_HOME",
    "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
    "GEMINI_CLI_SYSTEM_DEFAULTS_PATH",
    "DISABLE_TELEMETRY",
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

/// What the stand-in agent saw.
struct Observed {
    /// Its argv, exactly.
    argv: Vec<String>,
    /// Its report: selected variables and the session files they name.
    text: String,
}

struct Fixture {
    _root: TempDir,
    base: PathBuf,
    developer_home: PathBuf,
    ah_home: PathBuf,
    repo: PathBuf,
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
    /// records its argv (NUL-separated, so a multi-line `--settings` value
    /// stays one element), the variables session settings set, and the
    /// contents of the session files they name.
    fn fake_agent(&self, name: &str, version: &str, argv: &Path, report: &Path) -> PathBuf {
        let script = self.base.join(name);
        ah_test_process_tree::write_executable(
            &script,
            format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '{version}'; exit 0; fi
printf '%s\0' "$@" > "{argv}"
{{
  for v in DISABLE_TELEMETRY SAC_M7_PROBE GEMINI_CLI_SYSTEM_SETTINGS_PATH ANTHROPIC_BASE_URL; do
    eval "val=\${{$v-UNSET}}"
    echo "env $v=$val"
  done
  if [ -n "$GEMINI_CLI_SYSTEM_SETTINGS_PATH" ]; then
    echo "--- system settings"
    cat "$GEMINI_CLI_SYSTEM_SETTINGS_PATH"
    echo
    for f in $(sed -n 's/.*"\(\/[^"]*-ignore\)".*/\1/p' "$GEMINI_CLI_SYSTEM_SETTINGS_PATH"); do
      echo "--- ignore file $f"
      cat "$f"
    done
  fi
}} > "{report}" 2>&1
exit 0
"#,
                argv = argv.display(),
                report = report.display(),
            ),
        )
        .expect("write the fake agent");
        script
    }

    /// Run `ah <launcher> <prompt>` with the fake agent, in place, unsandboxed.
    fn launch(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        log: &mut FailureLog,
    ) -> (Output, Observed) {
        let argv_file = self.base.join(format!("argv-{launcher}.bin"));
        let report_file = self.base.join(format!("report-{launcher}.txt"));
        let agent = self.fake_agent(
            &format!("fake-{launcher}"),
            version,
            &argv_file,
            &report_file,
        );
        let mut command = Command::new(ah_bin());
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
            .arg("review the code")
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
        let argv: Vec<String> = std::fs::read(&argv_file)
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .split('\0')
                    .filter(|arg| !arg.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let text = std::fs::read_to_string(&report_file).unwrap_or_default();
        log.note(&format!("argv: {argv:#?}\nreport:\n{text}"));
        (out, Observed { argv, text })
    }

    fn sessions_are_gone(&self) -> bool {
        let sessions = self.ah_home.join("agent-config/sessions");
        std::fs::read_dir(&sessions).map(|mut dir| dir.next().is_none()).unwrap_or(true)
    }
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The values of `flag` in `argv`.
fn values_of<'a>(argv: &'a [String], flag: &str) -> Vec<&'a str> {
    argv.windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

/// `commit-attribution = none` reaches Claude Code as the setting that
/// suppresses its co-author trailers, `attribution: {commit: "", pr: ""}`,
/// inside the one `--settings` the Claude launcher passes (Claude Code takes
/// one), beside the launcher's own process settings; `effort = "max"` is
/// `--effort max` and `telemetry = false` is `DISABLE_TELEMETRY=1`.
#[test]
fn sac_m7_commit_attribution_none_for_claude() {
    let mut log = FailureLog::new(SUITE, "commit-attribution-none-for-claude");
    let fixture = Fixture::new(
        r#"
[agent-config]
commit-attribution = "none"
effort = "max"
telemetry = false

[agent-config.env]
SAC_M7_PROBE = "on"
"#,
    );
    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &mut log,
    );
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "ah claude failed:\n{stderr}");
    let settings = values_of(&seen.argv, "--settings");
    assert_eq!(
        settings.len(),
        1,
        "exactly one --settings: {:#?}",
        seen.argv
    );
    let settings: serde_json::Value =
        serde_json::from_str(settings[0]).expect("--settings is a JSON document");
    assert_eq!(
        settings["attribution"],
        serde_json::json!({"commit": "", "pr": ""}),
        "{settings:#}"
    );
    assert!(
        settings.get("includeCoAuthoredBy").is_none(),
        "the deprecated key is not used: {settings:#}"
    );
    assert_eq!(
        values_of(&seen.argv, "--effort"),
        ["max"],
        "{:#?}",
        seen.argv
    );
    assert!(
        seen.text.contains("env DISABLE_TELEMETRY=1"),
        "{}",
        seen.text
    );
    assert!(seen.text.contains("env SAC_M7_PROBE=on"), "{}", seen.text);
    assert!(
        stderr.contains("setting commit-attribution") && stderr.contains("delivered"),
        "the report says so:\n{stderr}"
    );
    assert!(
        !fixture.developer_home.join(".claude").exists(),
        "the user's own Claude configuration is not written"
    );
}

/// Gemini CLI's session settings are a session-private system-settings file
/// named by `GEMINI_CLI_SYSTEM_SETTINGS_PATH`, with the session's ignore file
/// listed in it; both exist while the agent runs and are removed after it
/// exits, and the repository is untouched.
#[test]
fn sac_m7_gemini_session_settings_file_lives_with_the_session() {
    let mut log = FailureLog::new(SUITE, "gemini-session-settings-file");
    let fixture = Fixture::new(
        r#"
[agent-config]
telemetry = false
auto-memory = false

[agent-config.context]
ignore = ["/secrets/"]

[agent-config.ui]
theme = "light"
"#,
    );
    let (out, seen) = fixture.launch("gemini", "AH_GEMINI_BINARY", "0.68.0", &mut log);
    assert!(
        out.status.success(),
        "ah gemini failed:\n{}",
        stderr_of(&out)
    );
    let settings_path = seen
        .text
        .lines()
        .find_map(|line| line.strip_prefix("env GEMINI_CLI_SYSTEM_SETTINGS_PATH="))
        .expect("the variable is reported");
    assert!(
        settings_path
            .starts_with(&fixture.ah_home.join("agent-config/sessions").display().to_string()),
        "the file is in the session directory: {settings_path}"
    );
    let json_text: String = seen
        .text
        .split("--- system settings\n")
        .nth(1)
        .and_then(|rest| rest.split("--- ignore file").next())
        .expect("the agent read the settings file")
        .to_string();
    let settings: serde_json::Value = serde_json::from_str(json_text.trim()).expect("JSON");
    assert_eq!(
        settings["privacy"]["usageStatisticsEnabled"], false,
        "{settings:#}"
    );
    assert_eq!(
        settings["experimental"]["autoMemory"], false,
        "{settings:#}"
    );
    assert_eq!(settings["ui"]["theme"], "Default Light", "{settings:#}");
    assert!(
        seen.text.contains("--- ignore file") && seen.text.contains("/secrets/"),
        "{}",
        seen.text
    );
    assert!(
        !Path::new(settings_path).exists(),
        "teardown removes the settings file"
    );
    assert!(
        fixture.sessions_are_gone(),
        "teardown removes the session directory"
    );
    let status = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&fixture.repo)
        .reliable_output()
        .expect("git status");
    assert!(
        status.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
}

/// A launcher-owned variable in `agent-config.env` is refused naming the
/// launcher, and never reaches the agent.
#[test]
fn sac_m7_launch_refuses_a_launcher_owned_variable() {
    let mut log = FailureLog::new(SUITE, "launch-refuses-launcher-owned-variable");
    let fixture = Fixture::new(
        r#"
[agent-config.env]
ANTHROPIC_BASE_URL = "http://127.0.0.1:9/elsewhere"
"#,
    );
    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &mut log,
    );
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("ANTHROPIC_BASE_URL") && stderr.contains("Claude Code launcher"),
        "the refusal names the variable and the launcher:\n{stderr}"
    );
    assert!(
        !seen.argv.iter().any(|arg| arg.contains("127.0.0.1:9/elsewhere"))
            && !seen.text.contains("127.0.0.1:9/elsewhere"),
        "the value never reaches the agent"
    );
}
