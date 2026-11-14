// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launcher's agent is the agent that runs, whatever `--account` names.
//!
//! Issues `2026-11-14-ah-goose-with-a-claude-account-launches-claude-code-instead-of-goose`
//! and `2026-11-14-ah-goose-acp-opens-an-interactive-claude-code`: a launch
//! of `ah goose` given the bare name of a Claude account ran Claude Code,
//! because the account's agent overrode the launcher's (the rule that lets
//! `ah agent start --account <name>` with no `--agent` follow the account).
//! `ah goose` must run goose or refuse, naming the account's agent and the
//! launched one, and never start a different agent.
//!
//! The real `ah` binary runs throughout, with recording stand-ins for the
//! agents through the production `AH_<AGENT>_BINARY` seams (no LLM, no
//! network, no real account). Each stand-in records its argv and whether it
//! ran at all.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_process_output::ReliableOutput;
use serde_json::json;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

const SUITE: &str = "launch-agent-fixed-by-launcher";

/// A Claude account, which `ah goose` cannot use.
const CLAUDE_ACCOUNT: &str = "claude-main";
/// A Goose account (an OpenAI key), which `ah goose` can use.
const GOOSE_ACCOUNT: &str = "goose-main";

/// Variables of the runner's own environment that would decide where a
/// launch goes or which credential it sees.
const AMBIENT: &[&str] = &[
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "CARGO_HOME",
    "CARGO_TARGET_DIR",
    "IN_AGENT_SHELL",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GOOSE_PROVIDER",
    "TMUX",
];

struct Fixture {
    base: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    claude: PathBuf,
    goose: PathBuf,
    /// Written by the Claude stand-in when it runs.
    claude_ran: PathBuf,
    /// Written by the Goose stand-in when it runs: its argv.
    goose_ran: PathBuf,
    daemon: PrivateDaemon,
    _root: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        // Under `/tmp`, not `$TMPDIR`: the daemon's control socket must fit
        // `SUN_LEN`.
        let root = tempfile::Builder::new().prefix("ahfix").tempdir_in("/tmp").expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let home = base.join("home");
        let ah_home = base.join("h");
        let repo = base.join("repo");
        for dir in [&home, &ah_home, &repo] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
        for git in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=fix@example.invalid",
                "-c",
                "user.name=Fix",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let out =
                Command::new("git").args(git).current_dir(&repo).reliable_output().expect("git");
            assert!(out.status.success(), "git {git:?} failed");
        }
        store_accounts(&ah_home).await;
        let claude_ran = base.join("claude-ran.txt");
        let goose_ran = base.join("goose-ran.txt");
        let claude = stand_in(&base, "claude", "2.1.272 (Claude Code)", &claude_ran);
        let goose = stand_in(&base, "goose", "goose 1.50.1", &goose_ran);
        Self {
            daemon: PrivateDaemon::new(&ah_home),
            base,
            home,
            repo,
            claude,
            goose,
            claude_ran,
            goose_ran,
            _root: root,
        }
    }

    fn ah(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|name| name.starts_with("AH_")) {
                command.env_remove(name);
            }
        }
        for name in AMBIENT {
            command.env_remove(name);
        }
        command
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_CACHE_HOME", self.base.join("cache"))
            .env("AH_CLAUDE_BINARY", &self.claude)
            .env("AH_GOOSE_BINARY", &self.goose)
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_LOG_LEVEL", "error")
            // A shim of each agent first on PATH too, as the issues' repro
            // has it, so a launch that resolved the binary by name instead
            // of through the override still reaches a recording stand-in.
            .env("PATH", self.path_with_shims())
            .stdin(Stdio::null());
        self.daemon.configure(&mut command);
        command
    }

    fn path_with_shims(&self) -> std::ffi::OsString {
        let shims = self.base.join("shims");
        std::fs::create_dir_all(&shims).expect("shim directory");
        for (name, target) in [("claude", &self.claude), ("goose", &self.goose)] {
            let link = shims.join(name);
            if !link.exists() {
                std::os::unix::fs::symlink(target, link).expect("link a shim");
            }
        }
        let mut paths = vec![shims];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::join_paths(paths).expect("PATH")
    }

    /// `ah <launcher> <flags> --account <account>` with the options that
    /// keep it unrecorded, unsandboxed and non-interactive.
    fn launch(
        &self,
        launcher: &str,
        extra: &[&str],
        account: Option<&str>,
        log: &mut FailureLog,
    ) -> Output {
        let mut args = vec![
            launcher,
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--fs-snapshots",
            "disable",
            "--working-copy",
            "in-place",
            "--home-isolation",
            // Goose has no credential carrier that leaves the real HOME
            // untouched, so a stored goose account needs an isolated home.
            if account == Some(GOOSE_ACCOUNT) {
                "isolated"
            } else {
                "host"
            },
        ];
        args.extend_from_slice(extra);
        if let Some(account) = account {
            args.extend(["--account", account]);
        }
        args.push("Reply with OK.");
        self.run(&args, log)
    }

    fn run(&self, args: &[&str], log: &mut FailureLog) -> Output {
        let _ = std::fs::remove_file(&self.claude_ran);
        let _ = std::fs::remove_file(&self.goose_ran);
        let out = self.ah(args).reliable_output().expect("run ah");
        log.output(&format!("ah {}", args.join(" ")), &out);
        out
    }
}

/// A stand-in for the agent CLI: answers `--version`, and otherwise records
/// its argv in `ran`.
fn stand_in(dir: &Path, agent: &str, version: &str, ran: &Path) -> PathBuf {
    let script = dir.join(format!("fake-{agent}"));
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\n\
             {{ echo 'ran {agent}'; echo \"argv: $*\"; }} > {} 2>&1\n\
             exit 0\n",
            shell_words::quote(&ran.to_string_lossy())
        ),
    )
    .expect("write a stand-in agent");
    script
}

/// One Claude account and one Goose account, each with a credential of its
/// own, the way `ah credentials` stores them.
async fn store_accounts(ah_home: &Path) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let claude = Account::new(CLAUDE_ACCOUNT.to_string(), AgentSoftware::Claude);
    let goose = Account::new(GOOSE_ACCOUNT.to_string(), AgentSoftware::Goose);
    let mut registry = AccountRegistry::new();
    registry.add_account(claude.clone());
    registry.add_account(goose.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the registry");
    let expires_at_ms = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as i64)
        + 6 * 3_600_000;
    let claude_credential = json!({ "claudeAiOauth": {
        "accessToken": "sk-ant-oat01-fake-claude-main-access",
        "refreshToken": "sk-ant-ort01-fake-claude-main-refresh",
        "expiresAt": expires_at_ms,
        "scopes": ["user:inference", "user:profile"],
        "subscriptionType": "max"
    }});
    let goose_credential = json!({
        "GOOSE_PROVIDER": "openai",
        "OPENAI_API_KEY": "sk-proj-fake-goose-main"
    });
    for (account, credential) in [(&claude, claude_credential), (&goose, goose_credential)] {
        ah_credentials::storage::write_account_credentials(
            &config,
            account,
            &credential,
            None,
            None,
        )
        .await
        .expect("write a credential");
    }
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

/// What a launch that was refused for the account's agent must show: it
/// failed, started no agent at all, and its message names the account's
/// agent and the launched one.
fn assert_refused_naming_both(fixture: &Fixture, out: &Output, log: &FailureLog, what: &str) {
    let stderr = stderr_of(out);
    assert!(
        !out.status.success(),
        "{what} must be refused ({}):\n{stderr}",
        log.path().display()
    );
    assert!(
        !fixture.claude_ran.exists(),
        "{what} started Claude Code ({}):\n{stderr}",
        log.path().display()
    );
    assert!(
        !fixture.goose_ran.exists(),
        "{what} started goose although it was refused ({}):\n{stderr}",
        log.path().display()
    );
    assert!(
        stderr.contains("names a claude account") && stderr.contains("needs a goose account"),
        "{what}: the refusal must say the account is claude's and the launch needs goose's \
         ({}):\n{stderr}",
        log.path().display()
    );
}

/// The issue's first repro: the bare name of a Claude account given to
/// `ah goose`. It never starts Claude Code; it is refused with the reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_goose_refuses_a_claude_account_instead_of_running_claude() {
    let mut log = FailureLog::new(
        SUITE,
        "ah_goose_refuses_a_claude_account_instead_of_running_claude",
    );
    let fixture = Fixture::new().await;
    let out = fixture.launch("goose", &[], Some(CLAUDE_ACCOUNT), &mut log);
    assert_refused_naming_both(&fixture, &out, &log, "ah goose --account <claude account>");
}

/// The second issue's launch: the ACP flavour with a Claude account. The
/// same refusal, and no interactive Claude Code.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_goose_acp_refuses_a_claude_account_instead_of_running_claude() {
    let mut log = FailureLog::new(
        SUITE,
        "ah_goose_acp_refuses_a_claude_account_instead_of_running_claude",
    );
    let fixture = Fixture::new().await;
    let out = fixture.launch("goose", &["--acp"], Some(CLAUDE_ACCOUNT), &mut log);
    assert_refused_naming_both(
        &fixture,
        &out,
        &log,
        "ah goose --acp --account <claude account>",
    );
}

/// `ah agent start --agent goose` names its agent explicitly, so it is
/// fixed like a launcher's; only an `ah agent start` with no `--agent`
/// follows its account (`agent_account_label.rs`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_start_with_an_explicit_agent_refuses_another_agents_account() {
    let mut log = FailureLog::new(
        SUITE,
        "agent_start_with_an_explicit_agent_refuses_another_agents_account",
    );
    let fixture = Fixture::new().await;
    let out = fixture.run(
        &[
            "agent",
            "start",
            "--agent",
            "goose",
            "--non-interactive",
            "--fs-snapshots",
            "disable",
            "--working-copy",
            "in-place",
            "--account",
            CLAUDE_ACCOUNT,
            "--prompt",
            "Reply with OK.",
        ],
        &mut log,
    );
    assert_refused_naming_both(
        &fixture,
        &out,
        &log,
        "ah agent start --agent goose --account <claude account>",
    );
}

/// Control for the refusals: the launches those tests refuse run goose, with
/// no Claude Code, when the account is goose's, or when none is named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_goose_runs_goose_on_a_goose_account_and_on_none() {
    let mut log = FailureLog::new(SUITE, "ah_goose_runs_goose_on_a_goose_account_and_on_none");
    let fixture = Fixture::new().await;
    for account in [Some(GOOSE_ACCOUNT), None] {
        let out = fixture.launch("goose", &[], account, &mut log);
        let stderr = stderr_of(&out);
        assert!(
            out.status.success() && fixture.goose_ran.exists() && !fixture.claude_ran.exists(),
            "ah goose (account: {account:?}) must run goose and never Claude Code ({}):\n{stderr}",
            log.path().display()
        );
    }
}

/// The ACP flavour runs goose's ACP server, `goose acp`, and never an
/// interactive terminal UI of another agent (the second issue's
/// "Expected"), on a goose account and on none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_goose_acp_runs_goose_acp_and_never_claude() {
    let mut log = FailureLog::new(SUITE, "ah_goose_acp_runs_goose_acp_and_never_claude");
    let fixture = Fixture::new().await;
    for account in [Some(GOOSE_ACCOUNT), None] {
        let out = fixture.launch("goose", &["--acp"], account, &mut log);
        // The stand-in does not speak ACP, so the launch itself fails after
        // `goose acp` ran; the refusal this test must not see is another one.
        assert!(
            !stderr_of(&out).contains("needs a goose account"),
            "ah goose --acp (account: {account:?}) was refused ({})",
            log.path().display()
        );
        assert!(
            !fixture.claude_ran.exists(),
            "ah goose --acp (account: {account:?}) started Claude Code ({})",
            log.path().display()
        );
        let ran = std::fs::read_to_string(&fixture.goose_ran).unwrap_or_default();
        assert!(
            ran.contains("ran goose") && ran.contains("argv: acp"),
            "ah goose --acp (account: {account:?}) must run `goose acp`, got {ran:?} ({})",
            log.path().display()
        );
    }
}

/// A label of another agent's account is refused the same way when the
/// launch's agent is named with `ah agent start --agent`, which does not go
/// through a launcher's own label check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_start_with_an_explicit_agent_refuses_another_agents_account_label() {
    let mut log = FailureLog::new(
        SUITE,
        "agent_start_with_an_explicit_agent_refuses_another_agents_account_label",
    );
    let fixture = Fixture::new().await;
    let label = format!("claude:{CLAUDE_ACCOUNT}");
    let out = fixture.run(
        &[
            "agent",
            "start",
            "--agent",
            "goose",
            "--non-interactive",
            "--fs-snapshots",
            "disable",
            "--working-copy",
            "in-place",
            "--account",
            &label,
            "--prompt",
            "Reply with OK.",
        ],
        &mut log,
    );
    assert_refused_naming_both(
        &fixture,
        &out,
        &log,
        "ah agent start --agent goose --account claude:<name>",
    );
}
