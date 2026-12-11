// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `--account` takes the label `ah accounts list` prints.
//!
//! Issue `2026-11-14-a-launch-with-the-account-label-ah-accounts-list-prints-fails-with-an-opaque-remote-proxy-400`:
//! `ah accounts list` prints each account as `<agent>:<name>`, and a launch
//! given that label used it verbatim as the account name. Locally it matched
//! no account; through a remote LLM proxy the hub refused it with a bare
//! `remote_proxy_invalid_capture_session_request`. The label is now reduced
//! to the name when its agent is the launched one, and refused, before the
//! launch does anything, with the reason when it is not.
//!
//! The real `ah` binary runs throughout: `ah accounts list` prints the label
//! the launch is then given, and `ah claude` launches a stand-in for Claude
//! Code through the production `AH_CLAUDE_BINARY` seam (no LLM, no network).
//! The stand-in records the credential it was handed, which tells the two
//! stored accounts apart.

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

const SUITE: &str = "agent-account-label";

/// The name the launches use. A Claude account and a Codex account both
/// carry it, each with its own credential, so a launch that dropped the
/// label's agent could land on the wrong one; [`OTHER`] is a second Claude
/// account, whose credential a launch that ignored `--account` could get.
const NAMED: &str = "agy-20261020173213";
const OTHER: &str = "other-account";
/// A name only a Codex account carries: `claude:<CODEX_ONLY>` names no account.
const CODEX_ONLY: &str = "codex-only";

fn claude_token(name: &str) -> String {
    format!("sk-ant-oat01-fake-{name}-access")
}

fn codex_key(name: &str) -> String {
    format!("sk-proj-fake-codex-{name}")
}

/// Variables of the test runner's own environment, beyond every `AH_*`
/// (the suite's daemon and socket paths, a remote proxy or server, an
/// enclosing session or branch), that would decide where a launch goes or
/// which credential it sees.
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
    "CODEX_HOME",
    "TMUX",
];

struct Fixture {
    base: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
    observed: PathBuf,
    // Dropped before the directory it lives in: stops a daemon a launch
    // auto-started, by the pid it recorded.
    daemon: PrivateDaemon,
    _root: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        // Under `/tmp`, not `$TMPDIR`: the daemon's control socket must fit
        // `SUN_LEN`, which a macOS `$TMPDIR` path can exceed.
        let root = tempfile::Builder::new().prefix("ahlbl").tempdir_in("/tmp").expect("temp root");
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
                "user.email=label@example.invalid",
                "-c",
                "user.name=Label",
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
        let observed = base.join("observed.txt");
        let claude = stand_in(&base, "claude", "2.1.272 (Claude Code)", &observed);
        let codex = stand_in(&base, "codex", "codex-cli 0.50.0", &observed);
        Self {
            daemon: PrivateDaemon::new(&ah_home),
            base,
            home,
            repo,
            claude,
            codex,
            observed,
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
            .env("AH_CODEX_BINARY", &self.codex)
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_LOG_LEVEL", "error")
            .stdin(Stdio::null());
        // `AH_HOME`, the daemon database, sockets and pid file, all inside
        // this fixture.
        self.daemon.configure(&mut command);
        command
    }

    /// `ah claude --account <account>`, unrecorded and unsandboxed: the
    /// properties under test are which account reaches the agent and what a
    /// refusal says.
    fn launch(&self, account: &str, log: &mut FailureLog) -> Output {
        self.run_launch(
            &[
                "claude",
                "--no-record",
                "--no-sandbox",
                "--non-interactive",
                "--fs-snapshots",
                "disable",
                "--working-copy",
                "in-place",
                "--account",
                account,
                "Reply with OK.",
            ],
            log,
        )
    }

    /// `ah agent start --account <account>` with no `--agent`: the account
    /// decides the agent (`--agent` defaults to codex).
    fn agent_start(&self, account: &str, log: &mut FailureLog) -> Output {
        self.run_launch(
            &[
                "agent",
                "start",
                // Not a sandbox test: unsandboxed, as `ah agent start` was by
                // default before Sandbox Profiles SBP-M3.
                "--no-sandbox",
                "--non-interactive",
                "--fs-snapshots",
                "disable",
                "--working-copy",
                "in-place",
                "--account",
                account,
                "--prompt",
                "Reply with OK.",
            ],
            log,
        )
    }

    fn run_launch(&self, args: &[&str], log: &mut FailureLog) -> Output {
        let _ = std::fs::remove_file(&self.observed);
        let out = self.ah(args).reliable_output().expect("run ah");
        log.output(&format!("ah {}", args.join(" ")), &out);
        out
    }

    fn observed(&self) -> Option<String> {
        std::fs::read_to_string(&self.observed).ok()
    }
}

/// A stand-in for the `agent` CLI that answers the catalog's `--version`
/// probe with `version`, and otherwise records which agent ran and every
/// place a credential can reach it: the environment and the credential
/// files of the homes it runs in.
fn stand_in(dir: &Path, agent: &str, version: &str, observed: &Path) -> PathBuf {
    let script = dir.join(format!("fake-{agent}"));
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\n\
             {{\n\
             echo 'ran {agent}'\n\
             env\n\
             cat \"$HOME/.claude/.credentials.json\" 2>/dev/null\n\
             cat \"${{CLAUDE_CONFIG_DIR:-/nonexistent}}/.credentials.json\" 2>/dev/null\n\
             cat \"${{CODEX_HOME:-$HOME/.codex}}/auth.json\" 2>/dev/null\n\
             }} > {} 2>&1\n\
             exit 0\n",
            shell_words::quote(&observed.to_string_lossy())
        ),
    )
    .expect("write a stand-in agent");
    script
}

/// Claude accounts [`NAMED`] and [`OTHER`] and a Codex account [`NAMED`],
/// each with a credential of its own, the way `ah credentials` stores them.
async fn store_accounts(ah_home: &Path) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let accounts = [
        Account::new(OTHER.to_string(), AgentSoftware::Claude),
        Account::new(NAMED.to_string(), AgentSoftware::Codex),
        Account::new(NAMED.to_string(), AgentSoftware::Claude),
        Account::new(CODEX_ONLY.to_string(), AgentSoftware::Codex),
    ];
    let mut registry = AccountRegistry::new();
    for account in &accounts {
        registry.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the registry");
    let expires_at_ms = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as i64)
        + 6 * 3_600_000;
    for account in &accounts {
        let credential = match account.agent {
            AgentSoftware::Codex => {
                json!({ "auth_mode": "apikey", "OPENAI_API_KEY": codex_key(&account.name) })
            }
            _ => json!({ "claudeAiOauth": {
                "accessToken": claude_token(&account.name),
                "refreshToken": format!("sk-ant-ort01-fake-{}-refresh", account.name),
                "expiresAt": expires_at_ms,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            }}),
        };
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

/// The label `ah accounts list` prints for the Claude account [`NAMED`].
fn listed_label(fixture: &Fixture, log: &mut FailureLog) -> String {
    let out = fixture.ah(&["accounts", "list"]).reliable_output().expect("ah accounts list");
    log.output("ah accounts list", &out);
    assert!(
        out.status.success(),
        "ah accounts list failed: {}",
        stderr_of(&out)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let label = format!("claude:{NAMED}");
    // Vacuity guard: the list prints the prefixed form the issue is about,
    // for both same-named accounts.
    let labels: Vec<&str> =
        stdout.lines().filter_map(|line| line.split_whitespace().next()).collect();
    assert!(
        labels.contains(&label.as_str()) && labels.contains(&format!("codex:{NAMED}").as_str()),
        "ah accounts list does not print both {NAMED} labels:\n{stdout}"
    );
    label
}

/// What a launch on the Claude account [`NAMED`] shows: the Claude stand-in
/// ran with that account's credential and no other account's.
fn ran_claude_on_named(observed: &str) -> bool {
    observed.starts_with("ran claude")
        && observed.contains(&claude_token(NAMED))
        && !observed.contains(&claude_token(OTHER))
        && !observed.contains(&codex_key(NAMED))
}

/// The label `ah accounts list` prints launches on that account, exactly as
/// the bare name does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_takes_the_account_label_accounts_list_prints() {
    let mut log = FailureLog::new(
        SUITE,
        "a_launch_takes_the_account_label_accounts_list_prints",
    );
    let fixture = Fixture::new().await;
    let label = listed_label(&fixture, &mut log);

    for given in [label.as_str(), NAMED] {
        let out = fixture.launch(given, &mut log);
        let observed = fixture.observed().unwrap_or_default();
        log.note(&format!("observed for --account {given}:\n{observed}"));
        assert!(
            out.status.success() && ran_claude_on_named(&observed),
            "ah claude --account {given} failed, never ran the agent, or handed it another \
             account's credential ({}):\n{}",
            log.path().display(),
            stderr_of(&out)
        );
    }
}

/// A label of another agent's account is refused before the agent starts,
/// and the refusal names both agents and where to find the right label.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_refuses_another_agents_account_label_and_says_why() {
    let mut log = FailureLog::new(
        SUITE,
        "a_launch_refuses_another_agents_account_label_and_says_why",
    );
    let fixture = Fixture::new().await;
    let out = fixture.launch(&format!("codex:{NAMED}"), &mut log);
    let stderr = stderr_of(&out);
    assert!(
        !out.status.success()
            && stderr.contains("names a codex account")
            && stderr.contains("needs a claude account")
            && stderr.contains("ah accounts list"),
        "the refusal must name both agents and the list ({}):\n{stderr}",
        log.path().display()
    );
    assert!(
        fixture.observed().is_none(),
        "no agent may start on a refused --account"
    );
}

/// `ah agent start` takes the label too, and the label decides which of the
/// same-named accounts it means: `--agent` defaults to codex, which has an
/// account [`NAMED`] of its own, yet `claude:<NAMED>` starts claude on the
/// Claude account, as the account's agent decides the launch's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_start_takes_the_label_and_its_agent() {
    let mut log = FailureLog::new(SUITE, "agent_start_takes_the_label_and_its_agent");
    let fixture = Fixture::new().await;
    let label = listed_label(&fixture, &mut log);
    let out = fixture.agent_start(&label, &mut log);
    let observed = fixture.observed().unwrap_or_default();
    log.note(&format!("observed:\n{observed}"));
    assert!(
        out.status.success() && ran_claude_on_named(&observed),
        "ah agent start --account {label} did not start claude on the Claude account \
         {NAMED} ({}):\n{}",
        log.path().display(),
        stderr_of(&out)
    );
}

/// A label names exactly its agent's account: `ah claude --account
/// claude:<CODEX_ONLY>`, where only a Codex account carries the name, is not
/// found, rather than starting Codex on the same-named Codex account (the
/// bare name's fallback across agents, whose account then decides the agent).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_label_never_lands_on_another_agents_same_named_account() {
    let mut log = FailureLog::new(
        SUITE,
        "a_label_never_lands_on_another_agents_same_named_account",
    );
    let fixture = Fixture::new().await;
    let given = format!("claude:{CODEX_ONLY}");
    let out = fixture.launch(&given, &mut log);
    let stderr = stderr_of(&out);
    assert!(
        !out.status.success() && stderr.contains(&format!("'{given}' not found")),
        "ah claude --account {given} must fail, naming the label ({}):\n{stderr}",
        log.path().display()
    );
    assert!(
        fixture.observed().is_none(),
        "no agent may start on a label no account of its agent carries ({})",
        log.path().display()
    );
}

/// `ah review` checks a label against the agent its reviewers run before
/// the review exists: a dry run, which launches nothing either way, is
/// refused, and no run directory is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_refuses_another_agents_account_label_up_front() {
    let mut log = FailureLog::new(
        SUITE,
        "a_review_refuses_another_agents_account_label_up_front",
    );
    let fixture = Fixture::new().await;
    std::fs::write(fixture.repo.join("reviewed.txt"), "subject\n").expect("write a subject");
    let out = fixture
        .ah(&[
            "review",
            "codebase",
            "--dry-run",
            "--agent",
            "codex",
            "--account",
            &format!("claude:{NAMED}"),
        ])
        .reliable_output()
        .expect("run ah review");
    log.output("ah review codebase --dry-run", &out);
    let stderr = stderr_of(&out);
    assert!(
        !out.status.success()
            && stderr.contains("names a claude account")
            && stderr.contains("needs a codex account"),
        "the review must be refused up front, naming both agents ({}):\n{stderr}",
        log.path().display()
    );
    assert!(
        !fixture.repo.join("target/ah-review").exists(),
        "a refused review must create no run directory"
    );
}
