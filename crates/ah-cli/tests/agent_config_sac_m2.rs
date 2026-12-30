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

#[path = "common/own_home.rs"]
mod own_home;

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
    // The recorder of the session the tests may run in: a launch must never
    // hand that recorder its launch prompt (each typed launch runs under a
    // recorder of its own).
    "AH_RECORDER_IPC_SOCKET",
    "AH_RECORDER_LAUNCH_PROMPT_TOKEN",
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

    /// Run `ah <launcher> … <prompt>` with the fake agent, in place,
    /// unsandboxed, without transparent request capture (`--no-monitoring`):
    /// what these launches check is what `ah` delivers around the agent, which
    /// capture does not change, and a captured launch with no recorder waits
    /// up to 15 s for a notification subscriber whenever the test inherits an
    /// agent session's command-trace socket (`AH_CMDTRACE_SOCKET`, see
    /// [`Self::launch_recording`]).
    fn launch(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        extra: &[&str],
        log: &mut FailureLog,
    ) -> (Output, String) {
        self.launch_with_env(launcher, binary_env, version, extra, &[], false, log)
    }

    /// [`Self::launch`] with transparent request capture left on, for a test
    /// that checks the capture wrapper's route.
    fn launch_captured(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        extra: &[&str],
        log: &mut FailureLog,
    ) -> (Output, String) {
        self.launch_with_env(launcher, binary_env, version, extra, &[], true, log)
    }

    /// [`Self::launch`] with extra environment variables for `ah`, and with
    /// transparent request capture left on when `capture`.
    #[allow(clippy::too_many_arguments)]
    fn launch_with_env(
        &self,
        launcher: &str,
        binary_env: &str,
        version: &str,
        extra: &[&str],
        env: &[(&str, &str)],
        capture: bool,
        log: &mut FailureLog,
    ) -> (Output, String) {
        let observed = self.base.join(format!("observed-{launcher}-{}.txt", extra.len()));
        let _ = std::fs::remove_file(&observed);
        let agent = self.fake_agent(&format!("fake-{launcher}"), version, &observed);
        let mut command = Command::new(ah_bin());
        for name in AMBIENT {
            command.env_remove(name);
        }
        own_home::use_home(&mut command, &self.developer_home);
        command.arg(launcher);
        if !capture {
            command.arg("--no-monitoring");
        }
        command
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

    // Rule 1: Claude Code reads the session directory it is named. This
    // launch keeps request capture on, so delivery and teardown are covered
    // through the capture wrapper too (the other route is
    // `sac_m2_unwrapped_launch_tears_down_its_delivery`).
    let (out, seen) = fixture.launch_captured(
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
    // The prompt of a one-shot launch reaches Gemini through a file below the
    // home the agent uses. `ah` removes the file; its folder is all that stays.
    let written = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("list a folder of the user's home")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    };
    let user_gemini = fixture.developer_home.join(".gemini");
    assert_eq!(
        written(&user_gemini),
        ["agent-harbor-prompts"],
        "no configuration is written to the user's home"
    );
    assert!(
        written(&user_gemini.join("agent-harbor-prompts")).is_empty(),
        "the prompt file is removed when the agent has ended"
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
        // Capture stays on: the endpoint override is what takes this launch
        // off the capture wrapper.
        true,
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
        true,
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
        own_home::use_home(&mut command, &fixture.developer_home);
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

// ---------------------------------------------------------------------------
// SAC-M8: the launch prompt is typed as a user message of its own
// ---------------------------------------------------------------------------

/// The line a launch is given as its prompt: a command and its arguments.
const COMMAND_LINE: &str = "/review src/lib.rs";

/// The first line of the `ah-lib` base prompt every launch receives
/// (ANC-AREQ4), which heads the session preamble.
const PREAMBLE_HEADING: &str = "# Agent Harbor Environment System Instructions";

/// One agent without a system-prompt channel, whose launch prompt is typed
/// into its running session (`specs/Configuration.md` § "The launch prompt of
/// an `assembly` launch").
struct PreambleRow {
    /// `ah <launcher>`, or `ah agent start --agent <agent>` when `None`.
    launcher: Option<&'static str>,
    /// The `--agent` spelling.
    agent: &'static str,
    binary_env: &'static str,
    /// What the stand-in answers to `--version` for the configuration tests:
    /// a release the agent's configuration facet records cover.
    version: &'static str,
    /// What it answers when its launch prompt is typed: a release inside the
    /// agent's verified TUI-injection range
    /// (`ah_agents::notification_capability::VERIFIED_TUI_INJECTION`), so
    /// the recorder can tell when its first turn ends. `None`: the agent has
    /// no verified contract, and its launch prompt stays in the first turn.
    tui_version: Option<&'static str>,
}

const PREAMBLE_ROWS: &[PreambleRow] = &[
    PreambleRow {
        launcher: Some("codex"),
        agent: "codex",
        binary_env: "AH_CODEX_BINARY",
        version: "codex-cli 0.167.1",
        tui_version: Some("codex-cli 0.162.1"),
    },
    PreambleRow {
        launcher: Some("gemini"),
        agent: "gemini",
        binary_env: "AH_GEMINI_BINARY",
        version: "0.68.0",
        tui_version: Some("0.60.0"),
    },
    PreambleRow {
        launcher: None,
        agent: "qwen",
        binary_env: "AH_QWEN_BINARY",
        version: "0.23.4",
        tui_version: Some("0.23.4"),
    },
    PreambleRow {
        launcher: Some("copilot"),
        agent: "copilot",
        binary_env: "AH_COPILOT_BINARY",
        version: "1.0.105",
        tui_version: Some("1.0.40"),
    },
    PreambleRow {
        launcher: Some("opencode"),
        agent: "opencode",
        binary_env: "AH_OPENCODE_BINARY",
        version: "1.19.5",
        tui_version: Some("1.19.0"),
    },
    PreambleRow {
        launcher: Some("goose"),
        agent: "goose",
        binary_env: "AH_GOOSE_BINARY",
        version: "1.61.1",
        tui_version: Some("1.50.1"),
    },
    PreambleRow {
        launcher: Some("grok"),
        agent: "grok",
        binary_env: "AH_GROK_BINARY",
        version: "1.0.77",
        tui_version: Some("1.0.52"),
    },
    PreambleRow {
        launcher: Some("amp"),
        agent: "amp",
        binary_env: "AH_AMP_BINARY",
        version: "0.0.1794369644",
        tui_version: None,
    },
    PreambleRow {
        launcher: Some("agy"),
        agent: "agy",
        binary_env: "AH_ANTIGRAVITY_BINARY",
        version: "1.5.5",
        tui_version: Some("1.3.5"),
    },
];

/// What one invocation of the stand-in saw: its arguments, its standard
/// input when that is not a terminal (Codex's `exec -` and Gemini CLI's
/// headless mode read the prompt there; read for at most 5 s, in case `ah`
/// keeps the pipe open), and the line typed into its terminal after its first
/// turn, with the bracketed-paste markers it arrived in (`None`: nothing was
/// typed).
#[derive(Debug)]
struct Invocation {
    args: Vec<String>,
    stdin: Option<String>,
    typed: Option<String>,
}

impl Invocation {
    /// Every text the invocation was handed a prompt in at its start: its
    /// arguments, then its standard input (without the line end a pipe
    /// adds). This is the agent's first turn.
    fn prompt_texts(&self) -> Vec<&str> {
        let mut texts: Vec<&str> = self.args.iter().map(String::as_str).collect();
        texts.extend(
            self.stdin
                .as_deref()
                .map(|text| text.trim_end_matches('\n'))
                .filter(|text| !text.is_empty()),
        );
        texts
    }

    /// The line typed into its terminal, without the bracketed-paste markers.
    fn typed_line(&self) -> Option<String> {
        self.typed
            .as_deref()
            .map(|line| line.replace("\x1b[200~", "").replace("\x1b[201~", ""))
    }
}

impl Fixture {
    /// A stand-in agent that answers `--version` with `version` and, on every
    /// other invocation, records its arguments (NUL-separated) and its
    /// standard input in a directory of its own under `observed`.
    ///
    /// When `tui`, it then behaves as an interactive agent's TUI at the
    /// boundary the recorder watches (`ah_tui::notification_inject`): it turns
    /// bracketed paste on, reports its first turn starting and ending through
    /// `ah agent turn-boundary` (what the turn-boundary hooks Agent Harbor
    /// installs in a real agent's managed home run, each bounded by its 3 s
    /// recorder deadline), and records the line its terminal delivers within
    /// 10 s, the next user message.
    fn recording_agent(&self, name: &str, version: &str, observed: &Path, tui: bool) -> PathBuf {
        let script = self.base.join(name);
        let tui_part = if tui {
            format!(
                r#"boundary() {{ "{ah}" agent turn-boundary "$1" </dev/null >/dev/null 2>&1; }}
printf '\033[?2004h'
boundary started
sleep 0.3
boundary ended
if IFS= read -r -t 10 line; then printf '%s' "$line" > "$dir/typed"; boundary started; fi
"#,
                ah = ah_bin().display(),
            )
        } else {
            String::new()
        };
        ah_test_process_tree::write_executable(
            &script,
            format!(
                r#"#!/usr/bin/env bash
if [ "$1" = "--version" ] || [ "$1" = "version" ]; then echo '{version}'; exit 0; fi
dir="{observed}/$(date +%s%N)-$$"
mkdir -p "$dir"
printf '%s\0' "$@" > "$dir/args"
if [ ! -t 0 ]; then timeout 5 cat > "$dir/stdin"; fi
{tui_part}exit 0
"#,
                observed = observed.display(),
            ),
        )
        .expect("write the recording agent");
        script
    }

    /// The `ah` launch of `row`'s agent, unsandboxed and in place, with
    /// `prompt` (none: an empty start), headless unless `interactive`, and
    /// with neither transparent request capture nor monitoring: what is under
    /// test is what `ah` hands the agent (its argv, its terminal), which
    /// capture does not change, and a captured launch with no recorder waits
    /// up to 15 s for a notification subscriber whenever the test inherits an
    /// agent session's command-trace socket (`AH_CMDTRACE_SOCKET`, which that
    /// session's preload puts back into every process it starts, so the test
    /// cannot remove it; `llm-api-proxy`'s
    /// `raw_mitm_notification_subscriber_timeout`).
    fn agent_launch(
        &self,
        row: &PreambleRow,
        agent: &Path,
        prompt: Option<&str>,
        extra: &[&str],
        interactive: bool,
    ) -> Command {
        let mut command = Command::new(ah_bin());
        for name in AMBIENT {
            command.env_remove(name);
        }
        match row.launcher {
            Some(launcher) => command.arg(launcher),
            None => command.args(["agent", "start", "--agent", row.agent]),
        };
        command.args(["--no-record", "--no-monitoring"]);
        if !interactive {
            command.arg("--non-interactive");
        }
        command
            .args([
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--fs-snapshots",
                "disable",
            ])
            .args(extra)
            .arg("--cwd")
            .arg(&self.repo);
        if let Some(prompt) = prompt {
            match row.launcher {
                Some(_) => command.arg(prompt),
                None => command.args(["--prompt", prompt]),
            };
        }
        self.agent_env(&mut command, row, agent);
        command
    }

    /// The environment every launch of `row`'s stand-in `agent` runs with.
    fn agent_env(&self, command: &mut Command, row: &PreambleRow, agent: &Path) {
        own_home::use_home(command, &self.developer_home);
        command
            .current_dir(&self.repo)
            .env("AH_HOME", &self.ah_home)
            .env("AH_CACHE_HOME", self.ah_home.join("cache"))
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.db"))
            .env(row.binary_env, agent)
            .env("AH_LOG_LEVEL", "error");
    }

    /// Launch `row`'s agent with `prompt` and `extra` launch arguments,
    /// headless unless `interactive`, unrecorded, through the recording
    /// stand-in; return `ah`'s output and every invocation of the agent.
    fn launch_recording(
        &self,
        row: &PreambleRow,
        prompt: Option<&str>,
        extra: &[&str],
        interactive: bool,
        log: &mut FailureLog,
    ) -> (Output, Vec<Invocation>) {
        let observed = self.observation_dir(row);
        let agent = self.recording_agent(
            &format!("recording-{}", row.agent),
            row.version,
            &observed,
            false,
        );
        let out = self
            .agent_launch(row, &agent, prompt, extra, interactive)
            .reliable_output()
            .expect("run ah");
        log.output(&format!("ah {} {prompt:?} {extra:?}", row.agent), &out);
        (out, self.invocations(row, &observed, log))
    }

    /// Launch `row`'s agent interactively with [`COMMAND_LINE`] as its
    /// prompt, under the recorder that owns its terminal, as a recorded
    /// `ah <agent>` launch runs: `ah agent record` (headless, as with no
    /// terminal to show a viewer on) with the unrecorded launch as its
    /// child. The stand-in behaves as a TUI ([`Self::recording_agent`]).
    /// Returns the recorder's output and every invocation of the agent.
    fn launch_typed(&self, row: &PreambleRow, log: &mut FailureLog) -> (Output, Vec<Invocation>) {
        let observed = self.observation_dir(row);
        let agent = self.recording_agent(
            &format!("tui-{}", row.agent),
            row.tui_version.unwrap_or(row.version),
            &observed,
            true,
        );
        let launch = self.agent_launch(row, &agent, Some(COMMAND_LINE), &[], true);
        let mut command = Command::new(ah_bin());
        for name in AMBIENT {
            command.env_remove(name);
        }
        command
            .args([
                "agent",
                "record",
                "--headless",
                "--no-monitoring",
                "--out-file",
            ])
            .arg(observed.join("recording.ahr"))
            .arg("--")
            .arg(launch.get_program())
            .args(launch.get_args());
        self.agent_env(&mut command, row, &agent);
        let out = command.reliable_output().expect("run ah agent record");
        log.output(
            &format!("ah agent record -- ah {} (typed)", row.agent),
            &out,
        );
        (out, self.invocations(row, &observed, log))
    }

    /// A fresh directory the stand-in of `row` records its invocations in.
    fn observation_dir(&self, row: &PreambleRow) -> PathBuf {
        let observed = self.base.join(format!("observed-{}-{}", row.agent, uuid_like()));
        std::fs::create_dir_all(&observed).expect("the observation directory");
        observed
    }

    /// Every invocation the stand-in of `row` recorded under `observed`, in
    /// order.
    fn invocations(
        &self,
        row: &PreambleRow,
        observed: &Path,
        log: &mut FailureLog,
    ) -> Vec<Invocation> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(observed)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        let invocations: Vec<Invocation> = dirs
            .iter()
            .map(|dir| Invocation {
                args: std::fs::read(dir.join("args"))
                    .unwrap_or_default()
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect(),
                stdin: std::fs::read_to_string(dir.join("stdin")).ok(),
                typed: std::fs::read_to_string(dir.join("typed")).ok(),
            })
            .collect();
        log.note(&format!(
            "{}: the agent's invocations: {invocations:#?}",
            row.agent
        ));
        invocations
    }
}

/// A short unique suffix for a scratch name.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The invocation that ran the session: the one whose first turn carries the
/// prompt or the preamble (others are the launcher's own probes).
fn session_invocation<'a>(row: &PreambleRow, invocations: &'a [Invocation]) -> &'a Invocation {
    invocations
        .iter()
        .find(|invocation| {
            invocation
                .prompt_texts()
                .iter()
                .any(|text| text.contains(COMMAND_LINE) || text.contains(PREAMBLE_HEADING))
        })
        .unwrap_or_else(|| {
            panic!(
                "{}: no invocation of the agent carried the prompt: {invocations:#?}",
                row.agent
            )
        })
}

/// SAC-M8 (`issues/2026-12-08-a-launch-prompt-that-is-a-command-loses-its-arguments-behind-the-session-preamble.org`;
/// `specs/Configuration.md` § "The launch prompt of an `assembly` launch";
/// operator decision 2026-12-09): for every agent without a system-prompt
/// channel whose TUI contract lets the recorder see its first turn end, an
/// interactive launch given `/review src/lib.rs` starts the agent with the
/// session preamble alone as its first turn, and the recorder then types
/// exactly `/review src/lib.rs` into the agent's terminal as a user turn of
/// its own, as the user would type it. Amp, with no verified contract, keeps
/// the line in its first turn, behind the preamble, and nothing is typed.
///
/// The agent is the recording stand-in, and the recorder the real one: what
/// is under test is what Agent Harbor hands the agent (its argv and what its
/// terminal delivers), not what a model makes of it; the real agents
/// expanding the command are `agent_config_sac_m8.rs`'s matrix. The
/// stand-in reports its own turn boundaries through `ah agent turn-boundary`,
/// the command a real agent's installed turn-boundary hooks run.
#[test]
fn sac_m8_launch_prompt_is_typed_as_its_own_turn_after_the_preamble() {
    let mut log = FailureLog::new(SUITE, "launch-prompt-typed-as-its-own-turn");
    let fixture = Fixture::new("");
    for row in PREAMBLE_ROWS {
        let (out, invocations) = fixture.launch_typed(row, &mut log);
        assert!(
            out.status.success(),
            "ah agent record -- ah {} failed:\n{}",
            row.agent,
            stderr_of(&out)
        );
        let session = session_invocation(row, &invocations);
        let first_turn = session.prompt_texts().join("\n");
        assert!(
            first_turn.contains(PREAMBLE_HEADING),
            "{}: the first turn carries the session preamble: {session:?}",
            row.agent,
        );
        if row.tui_version.is_none() {
            assert!(
                first_turn.contains(COMMAND_LINE),
                "{}: with no verified TUI contract, the line stays in the first turn: \
                 {session:?}",
                row.agent,
            );
            assert_eq!(
                session.typed, None,
                "{}: nothing is typed into an agent whose turn end cannot be seen",
                row.agent
            );
            continue;
        }
        assert!(
            !first_turn.contains(COMMAND_LINE),
            "{}: the first turn does not carry the launch prompt: {session:?}",
            row.agent,
        );
        assert_eq!(
            session.typed_line().as_deref(),
            Some(COMMAND_LINE),
            "{}: the launch prompt is typed as a user turn of its own, with its arguments: \
             {session:?}",
            row.agent,
        );
    }
}

/// A launch the decision does not apply to keeps the launch prompt in the
/// first turn, behind the preamble, as before: a headless launch (it has no
/// running session to type into), and an interactive one no recorder owns
/// (`--no-record`: nothing can type into it). An empty start's preamble rides
/// its first follow-up
/// (`agent::start::tests::a_launch_prompt_is_typed_only_where_the_recorder_sees_the_first_turn_end`).
#[test]
fn sac_m8_launch_prompt_stays_in_the_first_turn_without_a_session_to_type_into() {
    let mut log = FailureLog::new(SUITE, "launch-prompt-stays-in-the-first-turn");
    let fixture = Fixture::new("");
    let copilot = PREAMBLE_ROWS.iter().find(|row| row.agent == "copilot").unwrap();
    for interactive in [false, true] {
        let (out, invocations) =
            fixture.launch_recording(copilot, Some(COMMAND_LINE), &[], interactive, &mut log);
        assert!(out.status.success(), "{}", stderr_of(&out));
        let session = session_invocation(copilot, &invocations);
        let turn = session
            .prompt_texts()
            .into_iter()
            .find(|text| text.ends_with(COMMAND_LINE))
            .unwrap_or_else(|| panic!("the line ends the first turn: {session:?}"));
        assert!(
            turn.contains(PREAMBLE_HEADING) && turn != COMMAND_LINE,
            "interactive={interactive}: the preamble stays in front of the line: {turn}"
        );
    }
}

/// `issues/2026-12-08-copilot-cli-runs-on-auto-though-the-launch-reports-its-configured-model-delivered.org`:
/// an interactive `ah copilot` launch that names no model hands Copilot CLI
/// the configured `agent-config.agents.copilot.model` as `--model <id>` (the
/// value the launch report lists delivered), through the whole path: the
/// facet's launcher-model form, the plan's default model, the launch
/// configuration and the Copilot adapter's argv. A launch that names its own
/// model keeps it.
#[test]
fn sac_m8_interactive_copilot_launch_carries_the_configured_model() {
    let mut log = FailureLog::new(SUITE, "interactive-copilot-configured-model");
    let fixture = Fixture::new("[agent-config.agents.copilot]\nmodel = \"claude-haiku-4.5\"\n");
    let copilot = PREAMBLE_ROWS.iter().find(|row| row.agent == "copilot").unwrap();
    let model_args = |invocation: &Invocation| -> Vec<String> {
        invocation
            .args
            .windows(2)
            .filter(|pair| pair[0] == "--model")
            .map(|pair| pair[1].clone())
            .collect()
    };
    let (out, invocations) =
        fixture.launch_recording(copilot, Some(COMMAND_LINE), &[], true, &mut log);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let session = session_invocation(copilot, &invocations);
    assert!(
        session.args.iter().any(|arg| arg == "--interactive"),
        "an interactive launch: {:?}",
        session.args
    );
    assert_eq!(
        model_args(session),
        ["claude-haiku-4.5"],
        "the configured model on the interactive launch: {:?}",
        session.args
    );

    let (out, invocations) = fixture.launch_recording(
        copilot,
        Some(COMMAND_LINE),
        &["--model", "gpt-5-mini"],
        true,
        &mut log,
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(
        model_args(session_invocation(copilot, &invocations)),
        ["gpt-5-mini"],
        "the launch's own model wins"
    );
}
