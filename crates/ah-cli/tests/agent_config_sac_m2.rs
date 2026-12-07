// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M2 launch-level tests of Shared Agent Configuration
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/README.md` § "Delivery" and § "Capability
//! facets and the launch report").
//!
//! Each test runs the real `ah` binary against a real git repository and a real
//! `AH_HOME`, with the user's `[agent-config]` in `$AH_HOME/config.toml`.
//!
//! The agent is a stand-in shell script pinned through the production
//! `AH_<AGENT>_BINARY` seam. That is the one substitution, and it is
//! justified: what is under test is what Agent Harbor writes, names on the
//! command line and removes around the agent's lifetime, which the stand-in
//! observes from inside the launch (its argv, its `HOME`, the files present
//! while it runs) without an LLM, credentials or network. That a real agent
//! then expands the command is measured on the installed agents
//! (Commands.md § "Native forms") and is SAC-M8's matrix.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "agent-config-sac-m2";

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
    "_AH_TEST_HOME",
    // A provider endpoint override takes the launch off the capture wrapper
    // and onto the raw-`exec` path; each test chooses that path explicitly
    // (`sac_m2_unwrapped_launch_tears_down_its_delivery`).
    "ANTHROPIC_BASE_URL",
    "GOOGLE_GEMINI_BASE_URL",
];

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository that tracks its own Claude and Gemini `review` commands, a
/// developer home, and an `AH_HOME` whose user configuration is `config`.
struct Fixture {
    _root: TempDir,
    base: PathBuf,
    developer_home: PathBuf,
    ah_home: PathBuf,
    repo: PathBuf,
}

const TRACKED: &[(&str, &str)] = &[
    (
        ".claude/commands/review.md",
        "The repository's own review command.\n",
    ),
    (
        ".gemini/commands/review.toml",
        "description = \"repo\"\nprompt = \"The repository's review\"\n",
    ),
];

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
        for (path, text) in TRACKED {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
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

    /// Every byte the repository could lose: the tracked files, the exclude
    /// file, and git's view of the working tree.
    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        let mut snapshot = BTreeMap::new();
        for (path, _) in TRACKED {
            snapshot.insert(
                (*path).to_string(),
                std::fs::read(self.repo.join(path)).unwrap(),
            );
        }
        snapshot.insert(
            ".git/info/exclude".to_string(),
            std::fs::read(self.repo.join(".git/info/exclude")).unwrap_or_default(),
        );
        snapshot.insert(
            "git status".to_string(),
            git(
                &self.repo,
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignored",
                ],
            )
            .into_bytes(),
        );
        snapshot
    }

    /// A stand-in agent that answers `--version` with `version` and otherwise
    /// writes what it sees to `observed`: its argv, its `HOME`, and every file
    /// in the command directories Agent Harbor may deliver to.
    fn fake_agent(&self, name: &str, version: &str, observed: &Path) -> PathBuf {
        let script = self.base.join(name);
        ah_test_process_tree::write_executable(
            &script,
            format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '{version}'; exit 0; fi
{{
  echo "home=$HOME"
  prev=""
  for a in "$@"; do
    echo "arg=$a"
    if [ "$prev" = "--add-dir" ]; then
      find "$a" -type f | sort | while read -r f; do echo "add-dir-file=$f"; cat "$f"; done
    fi
    prev="$a"
  done
  for d in "$HOME/.gemini/commands" "$PWD/.gemini/commands" "$PWD/.claude/commands"; do
    [ -d "$d" ] && find "$d" -type f | sort | while read -r f; do echo "file=$f"; done
  done
  git status --porcelain --untracked-files=all | sed 's/^/git-status=/'
  sed 's/^/exclude=/' "$(git rev-parse --git-path info/exclude)" 
}} > "{}" 2>&1
exit 0
"#,
                observed.display()
            ),
        )
        .expect("write the fake agent");
        script
    }

    /// Run `ah <launcher> … <prompt>` with the fake agent, in place, unsandboxed.
    fn launch(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        extra: &[&str],
        log: &mut FailureLog,
    ) -> (Output, String) {
        self.launch_with_env(launcher, binary_env, version, extra, &[], log)
    }

    /// [`Self::launch`] with extra environment variables for `ah`.
    fn launch_with_env(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        extra: &[&str],
        env: &[(&str, &str)],
        log: &mut FailureLog,
    ) -> (Output, String) {
        let observed = self.base.join(format!("observed-{launcher}-{}.txt", extra.len()));
        let _ = std::fs::remove_file(&observed);
        let agent = self.fake_agent(&format!("fake-{launcher}"), version, &observed);
        let mut command = Command::new(ah_bin());
        for name in AMBIENT {
            command.env_remove(name);
        }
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
            .args(extra)
            .arg("--cwd")
            .arg(&self.repo)
            .arg("review the code")
            .current_dir(&self.repo)
            .env("HOME", &self.developer_home)
            .env("AH_HOME", &self.ah_home)
            .env("AH_CACHE_HOME", self.ah_home.join("cache"))
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.db"))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("GEMINI_API_KEY", "not-a-real-key")
            .env(binary_env, &agent)
            .env("AH_LOG_LEVEL", "error")
            .envs(env.iter().copied());
        let out = command.reliable_output().expect("run ah");
        log.output(&format!("ah {launcher} {extra:?}"), &out);
        let seen = std::fs::read_to_string(&observed).unwrap_or_default();
        log.note(&format!("observed by the agent:\n{seen}"));
        (out, seen)
    }
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const TWO_COMMANDS: &str = r#"
[agent-config.commands.review]
description = "Review a file for correctness bugs"
prompt = "Review $ARGUMENTS for correctness bugs."

[agent-config.commands.lint]
description = "Lint"
prompt = "Lint $ARGUMENTS."
"#;

/// A workspace with tracked `.claude/commands` and `.gemini/commands` is
/// byte-identical after launch and teardown, under each delivery rule:
/// Claude Code (rule 1, a session directory named with `--add-dir`), Gemini
/// in a managed home (rule 2) and Gemini in the user's own home (rule 3, where
/// the tracked `review.toml` is skipped and the new `lint.toml` is excluded and
/// removed).
#[test]
fn sac_m2_delivery_never_touches_tracked_files() {
    let mut log = FailureLog::new(SUITE, "delivery-never-touches-tracked-files");
    let fixture = Fixture::new(TWO_COMMANDS);
    let before = fixture.snapshot();

    // Rule 1: Claude Code reads the session directory it is named.
    let (out, seen) = fixture.launch(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &[],
        &mut log,
    );
    assert!(
        out.status.success(),
        "ah claude failed:\n{}",
        stderr_of(&out)
    );
    assert!(
        seen.contains("arg=--add-dir"),
        "the launch names the session directory:\n{seen}"
    );
    assert!(
        seen.contains("/.claude/commands/review.md") && seen.contains("Review $ARGUMENTS"),
        "the agent sees the delivered review command:\n{seen}"
    );
    assert!(
        !seen.contains("git-status="),
        "rule 1 writes nothing in the workspace:\n{seen}"
    );
    assert!(
        !fixture.developer_home.join(".claude").exists(),
        "the user's own Claude configuration is not written"
    );
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("command review") && stderr.contains("delivered"),
        "{stderr}"
    );
    assert_eq!(
        fixture.snapshot(),
        before,
        "the Claude launch left the repository as it was"
    );
    let sessions = fixture.ah_home.join("agent-config/sessions");
    assert!(
        std::fs::read_dir(&sessions).map(|mut dir| dir.next().is_none()).unwrap_or(true),
        "teardown removes the session directory"
    );

    // Rule 2: Gemini's managed home.
    let (out, seen) = fixture.launch("gemini", "AH_GEMINI_BINARY", "0.68.0", &[], &mut log);
    assert!(
        out.status.success(),
        "ah gemini failed:\n{}",
        stderr_of(&out)
    );
    let managed = fixture.ah_home.join("agents/gemini/.gemini/commands");
    assert!(
        seen.contains(&format!("file={}", managed.join("review.toml").display())),
        "the managed home holds the command while the agent runs:\n{seen}"
    );
    assert!(!managed.join("review.toml").exists(), "teardown removes it");
    assert_eq!(
        fixture.snapshot(),
        before,
        "the managed-home launch left the repository as it was"
    );

    // Rule 3: the user's own home is never written; the workspace takes what
    // is neither tracked nor present.
    let (out, seen) = fixture.launch(
        "gemini",
        "AH_GEMINI_BINARY",
        "0.68.0",
        &["--home-isolation", "host"],
        &mut log,
    );
    assert!(
        out.status.success(),
        "ah gemini --home-isolation host failed:\n{}",
        stderr_of(&out)
    );
    let workspace_commands = fixture.repo.join(".gemini/commands");
    assert!(
        seen.contains(&format!(
            "file={}",
            workspace_commands.join("lint.toml").display()
        )),
        "the new command is in the workspace while the agent runs:\n{seen}"
    );
    assert!(
        seen.contains("exclude=/.gemini/commands/lint.toml"),
        "the delivered file is excluded for the session:\n{seen}"
    );
    assert!(
        !seen.contains("git-status="),
        "git sees no change in the workspace while the agent runs:\n{seen}"
    );
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("location-occupied"),
        "the tracked review.toml is reported, not replaced:\n{stderr}"
    );
    assert!(
        !fixture.developer_home.join(".gemini").exists(),
        "the user's home is not written"
    );
    assert_eq!(
        fixture.snapshot(),
        before,
        "the host-home launch left the repository as it was"
    );
}

/// A launch whose provider endpoint is overridden runs its agent without the
/// capture wrapper, the path that used to `exec` the agent and so never tore
/// down: its rule-1 session directory and its rule-3 workspace file and
/// `info/exclude` block are still removed when the agent exits.
#[test]
fn sac_m2_unwrapped_launch_tears_down_its_delivery() {
    let mut log = FailureLog::new(SUITE, "unwrapped-launch-tears-down-its-delivery");
    let fixture = Fixture::new(TWO_COMMANDS);
    let before = fixture.snapshot();
    // Nothing listens there: the fake agent never connects.
    let endpoint = "http://127.0.0.1:9";

    let (out, seen) = fixture.launch_with_env(
        "claude",
        "AH_CLAUDE_BINARY",
        "2.1.322 (Claude Code)",
        &[],
        &[("ANTHROPIC_BASE_URL", endpoint)],
        &mut log,
    );
    assert!(
        out.status.success(),
        "ah claude failed:\n{}",
        stderr_of(&out)
    );
    assert!(
        seen.contains("/.claude/commands/review.md"),
        "the agent sees the delivered command:\n{seen}"
    );
    let sessions = fixture.ah_home.join("agent-config/sessions");
    assert!(
        std::fs::read_dir(&sessions).map(|mut dir| dir.next().is_none()).unwrap_or(true),
        "teardown removes the session directory of an unwrapped launch"
    );

    let (out, seen) = fixture.launch_with_env(
        "gemini",
        "AH_GEMINI_BINARY",
        "0.68.0",
        &["--home-isolation", "host"],
        &[("GOOGLE_GEMINI_BASE_URL", endpoint)],
        &mut log,
    );
    assert!(
        out.status.success(),
        "ah gemini --home-isolation host failed:\n{}",
        stderr_of(&out)
    );
    assert!(
        seen.contains("exclude=/.gemini/commands/lint.toml"),
        "the workspace file is delivered and excluded while the agent runs:\n{seen}"
    );
    assert_eq!(
        fixture.snapshot(),
        before,
        "the unwrapped launches left the repository as it was"
    );
}

/// `required = true` on a command Gemini cannot host fails the launch before
/// the agent starts, printing the report.
#[test]
fn sac_m2_required_command_fails_launch() {
    let mut log = FailureLog::new(SUITE, "required-command-fails-launch");
    let fixture = Fixture::new(
        r#"
[agent-config.commands.review]
description = "Review a file"
prompt = "Review $1 for correctness bugs."
required = true
"#,
    );
    let (out, seen) = fixture.launch("gemini", "AH_GEMINI_BINARY", "0.68.0", &[], &mut log);
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "the launch must fail:\n{stderr}");
    assert!(seen.is_empty(), "the agent never started:\n{seen}");
    assert!(stderr.contains("required"), "{stderr}");
    assert!(
        stderr.contains("command review"),
        "the report is printed:\n{stderr}"
    );
    assert!(
        stderr.contains("positional"),
        "with the missing feature:\n{stderr}"
    );
    assert!(
        !fixture.ah_home.join("agents/gemini/.gemini/commands").exists(),
        "nothing was delivered"
    );
}

/// `ah agent-config preview` prints the launch report without launching or
/// writing anything, and exits non-zero for an undeliverable required item.
#[test]
fn sac_m2_preview_reports_without_writing() {
    let mut log = FailureLog::new(SUITE, "preview-reports-without-writing");
    let fixture = Fixture::new(
        r#"
[agent-config.commands.review]
description = "Review a file"
prompt = "Review $1 for correctness bugs."

[agent-config.commands.summary]
description = "Summarise"
prompt = "Summarise $ARGUMENTS."
required = true

[agent-config.permissions]
deny = ["shell(git push*)"]
"#,
    );
    let preview = |agent: &str, version: &str| {
        let mut command = Command::new(ah_bin());
        for name in AMBIENT {
            command.env_remove(name);
        }
        let out = command
            .args([
                "agent-config",
                "preview",
                "--agent",
                agent,
                "--agent-version",
                version,
            ])
            .arg("--json")
            .current_dir(&fixture.repo)
            .env("HOME", &fixture.developer_home)
            .env("AH_HOME", &fixture.ah_home)
            .env("AH_DAEMON_DB_PATH", fixture.ah_home.join("daemon.db"))
            .env("AH_LOG_LEVEL", "error")
            .reliable_output()
            .expect("run ah agent-config preview");
        out
    };

    let out = preview("claude", "2.1.322");
    log.output("preview claude", &out);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let report: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("the --json report parses");
    let item = |report: &serde_json::Value, key: &str| -> serde_json::Value {
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["key"] == key)
            .cloned()
            .unwrap_or_else(|| panic!("no {key} in {report}"))
    };
    let review = item(&report, "agent-config.commands.review");
    assert_eq!(review["result"], "delivered", "{review}");
    assert_eq!(review["native_name"], "/review");
    // SAC-M6 delivers Claude Code's deny rules; the line is the emitter's.
    let deny = item(&report, "agent-config.permissions.deny");
    assert_eq!(deny["result"], "delivered", "{deny}");
    assert_eq!(deny["kind"], "permission", "{deny}");

    let out = preview("gemini", "0.68.0");
    log.output("preview gemini", &out);
    let report: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("the --json report parses");
    let review = item(&report, "agent-config.commands.review");
    assert_eq!(review["result"], "unsupported", "{review}");
    assert!(
        review["detail"].as_str().unwrap().contains("positional"),
        "{review}"
    );
    assert_eq!(
        item(&report, "agent-config.commands.summary")["result"],
        "delivered"
    );
    assert!(
        out.status.success(),
        "the required item is deliverable: {}",
        stderr_of(&out)
    );

    let out = preview("codex", "codex-cli 0.167.1");
    log.output("preview codex", &out);
    assert!(
        !out.status.success(),
        "a required command Codex cannot host fails the preview"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("the report is printed before the failure");
    assert_eq!(
        item(&report, "agent-config.commands.summary")["result"],
        "unsupported"
    );

    for written in ["agents", "agent-config"] {
        assert!(
            !fixture.ah_home.join(written).exists(),
            "preview writes nothing ({written} exists)"
        );
    }
}
