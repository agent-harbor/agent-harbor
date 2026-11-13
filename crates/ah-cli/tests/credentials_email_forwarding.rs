// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! Inbound Email M3B: `ah credentials email-forwarding` and the revocation
//! `ah credentials remove` runs first (`specs/Email-Login-Link-Forwarding.md`
//! § "Production Login-Mailbox Entry Point", "CLI"; `specs/CLI/credentials.md`).
//!
//! The client is the real `ah` binary in an isolated `AH_HOME`, addressing
//! the server through a `[servers.<name>]` catalog entry with a per-user API
//! key (written by the real `ah servers add`). The server is a real
//! in-process `ah-rest-server` over a SQLite file with inbound mailboxes
//! configured — ah-rest-server's own login-mailbox test fixtures, included by
//! path — and forwarded login mail goes through the signed inbound message
//! API, DKIM verification and purpose dispatch.
//!
//! # Fakes
//!
//! * **DNS** (`FixtureDns`): real DNS would tie the test to the network and to
//!   zones nobody can publish test keys in. The DKIM signatures are real.
//! * **The operator's terminal** (`ScriptedTerminal`, Credential-Automation
//!   M23 part T2C): `verify` and the IMAP-read probe need a person who
//!   confirms the rule and requests a sign-in mail from the LLM provider; the
//!   scripted terminal answers the same prompts and has the "requested" mail
//!   delivered (signed, through the inbound message API, or into the IMAP
//!   server), since no real provider can be asked for a sign-in mail in a
//!   test. The prompts themselves are the production ones.
//! * **The IMAP server** (part T2C): the embedded fake-IMAP listener of the
//!   server's inbound-email tests (`ah-rest-server/tests/email_fixtures/
//!   fake_imap.rs`, included by path) on a loopback socket. A real mailbox
//!   needs a provider account and the network; the fake speaks the IMAP4rev1
//!   subset the client sends and keeps the command log the test asserts on
//!   (only EXAMINE, scoped searches and BODY.PEEK[] fetches of matching
//!   UIDs, no flag changed), which no real server exposes.
//!
//! Every fixture value is invented. The test log records the commands' output
//! with every address, token and link replaced by `<redacted>`.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
#[path = "../../ah-rest-server/tests/email_fixtures/fake_imap.rs"]
mod fake_imap;
#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use ah_credentials::config::CredentialsConfig;
use ah_credentials::storage::{load_registry, save_registry};
use ah_credentials::types::{Account, AccountRegistry, AgentSoftware};
use inbound_email_support::TestLog;
use login_mailboxes_support::*;
use reqwest::StatusCode;

const KEY: &str = "lm-cli-key-2b8c4d";
const USER: &str = "cli-user";
const SERVER_NAME: &str = "mail-hub";

/// An isolated `ah` client home.
struct ClientHome {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl ClientHome {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        for sub in ["home", "ah-home", "state"] {
            std::fs::create_dir_all(root.join(sub)).expect("create home dirs");
        }
        Self { _dir: dir, root }
    }

    fn ah_home(&self) -> PathBuf {
        self.root.join("ah-home")
    }

    fn credentials_config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.ah_home().join("credentials")),
            ..CredentialsConfig::default()
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.args(args)
            .env("HOME", self.root.join("home"))
            .env("AH_HOME", self.ah_home())
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("AH_API_KEY")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            // The deployment's LLM API proxy (the setup agent's model): a
            // test that wants one sets it.
            .env_remove("AH_DEFAULT_LLM_PROVIDER_URL")
            .env_remove("AH_DEFAULT_LLM_PROVIDER_MODEL")
            .stdin(Stdio::null());
        cmd
    }

    /// Run `ah args…` to completion off the async workers.
    async fn run(&self, args: &[&str], log: &mut TestLog, secrets: &[String]) -> Output {
        let mut cmd = self.command(args);
        let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        record(log, args, &output, secrets);
        output
    }

    /// [`Self::run`] with no display in the environment: a `--via browser`
    /// setup then stops at its display preflight, before anything opens.
    async fn run_without_display(&self, args: &[&str], log: &mut TestLog) -> Output {
        let mut cmd = self.command(args);
        cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        record(log, args, &output, &[]);
        output
    }

    async fn add_account(&self, name: &str) {
        let config = self.credentials_config();
        let mut registry = load_registry(&config).await.unwrap_or_else(|_| AccountRegistry::new());
        registry.add_account(Account::new(name.to_string(), AgentSoftware::Claude));
        save_registry(&config, &registry).await.expect("save the registry");
    }

    async fn account(&self, name: &str) -> Option<Account> {
        load_registry(&self.credentials_config())
            .await
            .expect("load the registry")
            .find_account(name)
            .cloned()
    }

    async fn add_server(&self, url: &str, log: &mut TestLog) {
        let key_file = self.root.join("hub.apikey");
        std::fs::write(&key_file, format!("{KEY}\n")).expect("write the key file");
        let key_file = key_file.display().to_string();
        let output = self
            .run(
                &[
                    "servers",
                    "add",
                    SERVER_NAME,
                    url,
                    "--api-key-file",
                    &key_file,
                ],
                log,
                &[],
            )
            .await;
        assert!(output.status.success(), "ah servers add must succeed");
    }
}

fn redact(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_string(), |text, secret| {
            text.replace(secret.as_str(), "<redacted>")
        })
}

fn record(log: &mut TestLog, args: &[&str], output: &Output, secrets: &[String]) {
    log.record(format!(
        "$ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        args.join(" "),
        output.status.code(),
        redact(&String::from_utf8_lossy(&output.stdout), secrets),
        redact(&String::from_utf8_lossy(&output.stderr), secrets),
    ));
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The login address in `text` (the one word containing `.login-`).
fn address_in(text: &str) -> String {
    text.split_whitespace()
        .find(|word| word.contains(".login-") && word.contains('@'))
        .expect("the output carries the address")
        .trim_matches(|c: char| c == '"' || c == ',')
        .to_string()
}

async fn start_server(dir: &Path) -> Replica {
    let database = dir.join("cli-server.sqlite").display().to_string();
    Box::pin(Replica::start(&ServerSetup::single_user(
        &database,
        &[(KEY, USER)],
    )))
    .await
}

/// Wait until the server shows an open pending login for `account`.
async fn wait_for_pending(owner: &Api, account: &str) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let view = owner.get(account).await;
        if let Some(nonce) = view.body["pendingLogin"]["nonce"].as_str() {
            return nonce.to_string();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "receive never opened a pending login"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The login mail a `receive` waits for: the link it carries and the login
/// address the mail provider's filter forwards it to.
struct ForwardedMail<'a> {
    address: &'a str,
    link: &'a str,
}

/// Run `receive` while the forwarded mail is delivered once the login opens.
async fn receive_with_delivery(
    home: &ClientHome,
    server: &Replica,
    account: &str,
    mail: ForwardedMail<'_>,
    reveal: bool,
    log: &mut TestLog,
    secrets: &[String],
) -> Output {
    let mut args = vec![
        "credentials",
        "email-forwarding",
        "receive",
        account,
        "--profile",
        "claude",
        "--timeout-seconds",
        "60",
    ];
    if reveal {
        args.push("--reveal");
    }
    let mut cmd = home.command(&args);
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn receive");
    let waiting = tokio::task::spawn_blocking(move || child.reliable_wait_with_output());
    let owner = server.api_key(KEY);
    wait_for_pending(&owner, account).await;
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, mail.link), mail.address).await,
        "delivered"
    );
    let output = waiting.await.expect("join").expect("receive output");
    record(log, &args, &output, secrets);
    output
}

/// `setup` prints the address once, `status` shows metadata only, `receive`
/// reports `consumed` after a signed delivery (the link only with
/// `--reveal`), and `revoke` stops routing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_email_forwarding_cli_setup_receive_revoke() {
    let mut log = TestLog::new("email-forwarding-cli-setup-receive-revoke");
    let home = ClientHome::new();
    let server = start_server(&home.root).await;
    home.add_server(&server.base, &mut log).await;
    let account = "claude-cli";
    home.add_account(account).await;

    // Only the manual mode exists.
    let auto = home
        .run(
            &[
                "credentials",
                "email-forwarding",
                "setup",
                account,
                "--mode",
                "auto",
                "--server",
                SERVER_NAME,
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(!auto.status.success());
    assert!(stderr(&auto).contains("not implemented yet (CM5)"));
    // M23 CM5 parts A, A2, B and C: a playbook request that cannot run is
    // refused before the mailbox exists (the `setup` below would otherwise get
    // 409): Proton without --proton-accept-e2ee-off (part C), Outlook without
    // --microsoft-account, and the settings-UI path (`--via browser`, the
    // default) without a display the operator can see, which its preflight
    // refuses before any window opens (Fastmail, part C, as the others).
    //
    // The display refusals exist on Linux only: there "a display the operator
    // can see" is `WAYLAND_DISPLAY`/`DISPLAY`, which `run_without_display`
    // removes (`DisplaySession::require_operator_display_from`). On macOS and
    // Windows the operator's display is the login session itself, which an
    // environment variable cannot take away, so those cases would go on to
    // open a real setup window on the desktop of the machine running the test
    // (or, without a built Electron app, fail to find it). They are asserted
    // where the premise can be set up.
    let display_refusals: &[(&str, &str)] = if cfg!(target_os = "linux") {
        &[
            ("fastmail", "no display the operator can see"),
            ("yahoo", "no display the operator can see"),
            ("gmail", "no display the operator can see"),
        ]
    } else {
        &[]
    };
    for &(provider, expected) in [
        ("proton", "--proton-accept-e2ee-off"),
        ("outlook", "--microsoft-account"),
    ]
    .iter()
    .chain(display_refusals)
    {
        let refused = home
            .run_without_display(
                &[
                    "credentials",
                    "email-forwarding",
                    "setup",
                    account,
                    "--mode",
                    "playbook",
                    "--provider",
                    provider,
                    "--server",
                    SERVER_NAME,
                ],
                &mut log,
            )
            .await;
        assert!(!refused.status.success());
        assert!(stderr(&refused).contains(expected), "{provider}");
    }
    // M23 CM5 Tier 2 part T2A: `--mode agent-interactive` validates its
    // options and, with no model endpoint (no deployment LLM API proxy is
    // configured here), stops with `no-llm-endpoint` — all before the
    // mailbox exists (the `setup` below would otherwise get 409).
    for (extra, expected) in [
        (&[][..], "--webmail-url"),
        (
            &[
                "--webmail-url",
                "https://webmail.corp.example.net/",
                "--surface",
                "desktop",
            ][..],
            "desktop-client-unsupported",
        ),
        (
            &[
                "--webmail-url",
                "https://webmail.corp.example.net/",
                "--confirmation-sender-domain",
                "anthropic.com",
            ][..],
            "confirmation-domain-refused",
        ),
        (
            &["--webmail-url", "http://webmail.corp.example.net/"][..],
            "invalid-request",
        ),
        (
            &["--webmail-url", "https://webmail.corp.example.net/"][..],
            "no-llm-endpoint",
        ),
    ] {
        let mut args = vec![
            "credentials",
            "email-forwarding",
            "setup",
            account,
            "--mode",
            "agent-interactive",
            "--server",
            SERVER_NAME,
        ];
        args.extend_from_slice(extra);
        let refused = home.run_without_display(&args, &mut log).await;
        assert!(!refused.status.success());
        assert!(
            stderr(&refused).contains(expected),
            "{expected}: {}",
            stderr(&refused)
        );
    }
    // M23 CM5 Tier 2 part T2B: with the deployment's LLM API proxy named
    // (`AH_DEFAULT_LLM_PROVIDER_URL`, nothing listens there: no request is
    // made before the refusals), a run still needs a model, and then a
    // terminal for the origins and the consent — all before the mailbox
    // exists.
    for (env, expected) in [
        (
            &[("AH_DEFAULT_LLM_PROVIDER_URL", "http://127.0.0.1:9/v1")][..],
            "needs a model",
        ),
        (
            &[
                ("AH_DEFAULT_LLM_PROVIDER_URL", "http://127.0.0.1:9/v1"),
                ("AH_DEFAULT_LLM_PROVIDER_MODEL", "deployment-model"),
            ][..],
            "needs a terminal",
        ),
    ] {
        let mut cmd = home.command(&[
            "credentials",
            "email-forwarding",
            "setup",
            account,
            "--mode",
            "agent-interactive",
            "--webmail-url",
            "https://webmail.corp.example.net/",
            "--server",
            SERVER_NAME,
        ]);
        cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        for (name, value) in env {
            cmd.env(name, value);
        }
        let refused = tokio::task::spawn_blocking(move || cmd.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        record(
            &mut log,
            &["setup", "agent-interactive", expected],
            &refused,
            &[],
        );
        assert!(!refused.status.success());
        assert!(
            stderr(&refused).contains(expected),
            "{expected}: {}",
            stderr(&refused)
        );
    }
    // The setup-agent options belong to that mode.
    let misplaced = home
        .run_without_display(
            &[
                "credentials",
                "email-forwarding",
                "setup",
                account,
                "--mode",
                "manual",
                "--webmail-url",
                "https://webmail.corp.example.net/",
                "--server",
                SERVER_NAME,
            ],
            &mut log,
        )
        .await;
    assert!(!misplaced.status.success());
    assert!(stderr(&misplaced).contains("--mode agent-interactive"));
    // M23 CM5 part A2: `setup --mode playbook --json` prints exactly ONE JSON
    // document on stdout, also when the playbook fails after the mailbox
    // exists (here the access-token file is empty, which is found only when
    // the playbook starts): the address fields with the failure nested.
    let json_account = "claude-json";
    home.add_account(json_account).await;
    let empty_token = home.root.join("empty-gmail-token");
    std::fs::write(&empty_token, "").expect("write the empty token file");
    let empty_token = empty_token.to_string_lossy().into_owned();
    let json_args = [
        "credentials",
        "--json",
        "email-forwarding",
        "setup",
        json_account,
        "--mode",
        "playbook",
        "--provider",
        "gmail",
        "--via",
        "api",
        "--gmail-access-token-file",
        empty_token.as_str(),
        "--server",
        SERVER_NAME,
    ];
    let mut cmd = home.command(&json_args);
    let json_setup = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("setup --json");
    let documents: Vec<serde_json::Value> =
        serde_json::Deserializer::from_slice(&json_setup.stdout)
            .into_iter::<serde_json::Value>()
            .collect::<Result<_, _>>()
            .expect("stdout holds only JSON");
    let json_address = documents
        .first()
        .and_then(|doc| doc["address"].as_str())
        .unwrap_or_default()
        .to_string();
    record(
        &mut log,
        &json_args,
        &json_setup,
        std::slice::from_ref(&json_address),
    );
    assert!(
        !json_setup.status.success(),
        "a failed playbook fails setup"
    );
    assert_eq!(documents.len(), 1, "exactly one JSON document");
    let document = &documents[0];
    assert_eq!(document["action"], "set up");
    assert!(
        json_address.starts_with("claude-json.login-"),
        "{json_address}"
    );
    assert_eq!(document["playbook"]["action"], "playbook-failed");
    assert_eq!(document["playbook"]["error"], "invalid-request");
    assert_eq!(document["playbook"]["applied"], serde_json::json!([]));
    assert!(
        document["playbook"].get("window").is_none(),
        "no window for --via api"
    );
    assert!(
        stderr(&json_setup).contains("is empty"),
        "the error goes to stderr"
    );

    // An account missing from the local registry is refused.
    let missing = home
        .run(
            &[
                "credentials",
                "email-forwarding",
                "setup",
                "no-such-acct",
                "--mode",
                "manual",
                "--server",
                SERVER_NAME,
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(!missing.status.success());
    assert!(stderr(&missing).contains("not found"));

    let setup_args = [
        "credentials",
        "email-forwarding",
        "setup",
        account,
        "--mode",
        "manual",
        "--server",
        SERVER_NAME,
    ];
    let mut cmd = home.command(&setup_args);
    let setup = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("setup");
    let printed = stdout(&setup);
    let address = address_in(&printed);
    let token = token_of(&address);
    let link = fresh_link();
    let revealed_link = fresh_link();
    let secrets = vec![
        address.clone(),
        token.clone(),
        link.clone(),
        revealed_link.clone(),
    ];
    record(&mut log, &setup_args, &setup, &secrets);
    assert!(setup.status.success(), "setup succeeds");
    assert_eq!(
        printed.matches(address.as_str()).count(),
        1,
        "the address is printed once"
    );
    // M23 part T2C: the recipe (`--provider other` by default) replaced
    // M3B's one hard-coded `from:mail.anthropic.com` example.
    assert!(
        printed.contains("sender contains @mail.anthropic.com")
            && printed.contains("Do not forward all mail to this address."),
        "the filter to create is printed"
    );
    assert!(address.starts_with("claude-cli.login-"));
    assert_eq!(
        home.account(account).await.and_then(|a| a.login_mailbox_server).as_deref(),
        Some(server.base.as_str()),
        "the server is recorded in the account's metadata"
    );
    // The address is stored nowhere client-side.
    for entry in walk(&home.ah_home()) {
        let content = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&content).contains(&token),
            "a client file holds the login token"
        );
    }

    // status: metadata only, through the recorded server.
    for args in [
        vec!["credentials", "email-forwarding", "status", account],
        vec!["credentials", "--json", "email-forwarding", "status"],
    ] {
        let status = home.run(&args, &mut log, &secrets).await;
        assert!(status.status.success(), "status succeeds");
        let text = stdout(&status);
        assert!(text.contains(account));
        assert!(
            !text.contains(&address) && !text.contains(&token),
            "status never shows the address"
        );
    }

    // receive without --reveal: consumed, no link.
    let received = receive_with_delivery(
        &home,
        &server,
        account,
        ForwardedMail {
            address: &address,
            link: &link,
        },
        false,
        &mut log,
        &secrets,
    )
    .await;
    assert!(received.status.success(), "receive succeeds");
    let text = stdout(&received);
    assert!(text.contains("consumed") && text.contains(CLAUDE_SENDER));
    assert!(
        !text.contains(&link) && !stderr(&received).contains(&link),
        "the link needs --reveal"
    );

    // receive with --reveal: the link on stdout.
    let received = receive_with_delivery(
        &home,
        &server,
        account,
        ForwardedMail {
            address: &address,
            link: &revealed_link,
        },
        true,
        &mut log,
        &secrets,
    )
    .await;
    assert!(received.status.success(), "receive --reveal succeeds");
    assert!(stdout(&received).contains(&format!("link: {revealed_link}")));
    assert!(!stderr(&received).contains(&revealed_link));
    assert!(server.api_key(KEY).get(account).await.body["pendingLogin"].is_null());

    // revoke: routing stops, the recorded server is forgotten.
    let revoked = home
        .run(
            &["credentials", "email-forwarding", "revoke", account],
            &mut log,
            &secrets,
        )
        .await;
    assert!(revoked.status.success(), "revoke succeeds");
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &address).await,
        "unknown_login_address"
    );
    server
        .api_key(KEY)
        .get(account)
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    assert!(
        home.account(account)
            .await
            .expect("account kept")
            .login_mailbox_server
            .is_none()
    );
    let status = home
        .run(
            &[
                "credentials",
                "email-forwarding",
                "status",
                account,
                "--server",
                SERVER_NAME,
            ],
            &mut log,
            &secrets,
        )
        .await;
    assert!(
        !status.status.success(),
        "status of a revoked mailbox fails"
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// `ah credentials remove` revokes the login mailbox first; a failed revoke
/// blocks the removal unless `--force`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_credentials_remove_revokes_login_mailbox() {
    let mut log = TestLog::new("credentials-remove-revokes-login-mailbox");
    let home = ClientHome::new();
    let server = start_server(&home.root).await;
    let base = server.base.clone();
    home.add_server(&base, &mut log).await;
    let owner = server.api_key(KEY);

    let mut secrets = Vec::new();
    let mut addresses = Vec::new();
    for account in ["remove-ok", "remove-gone", "remove-blocked"] {
        home.add_account(account).await;
        let args = [
            "credentials",
            "email-forwarding",
            "setup",
            account,
            "--mode",
            "manual",
            "--server",
            SERVER_NAME,
        ];
        let mut cmd = home.command(&args);
        let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
            .await
            .expect("join")
            .expect("setup");
        assert!(output.status.success(), "setup {account}");
        let address = address_in(&stdout(&output));
        secrets.push(token_of(&address));
        secrets.push(address.clone());
        record(&mut log, &args, &output, &secrets);
        addresses.push(address);
    }

    // Removal revokes on the recorded server first.
    let removed = home.run(&["credentials", "remove", "remove-ok"], &mut log, &secrets).await;
    assert!(removed.status.success(), "remove succeeds");
    owner
        .get("remove-ok")
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    assert_eq!(
        server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &addresses[0]).await,
        "unknown_login_address"
    );
    assert!(home.account("remove-ok").await.is_none());

    // A mailbox already revoked on the server (404) counts as revoked.
    owner.revoke("remove-gone").await.expect(StatusCode::NO_CONTENT);
    let removed = home
        .run(
            &["credentials", "delete", "remove-gone"],
            &mut log,
            &secrets,
        )
        .await;
    assert!(
        removed.status.success(),
        "remove after a server-side revoke succeeds"
    );
    assert!(home.account("remove-gone").await.is_none());

    // The server is down: the revoke fails and blocks the removal...
    drop(owner);
    drop(server);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let blocked = home
        .run(
            &["credentials", "remove", "remove-blocked"],
            &mut log,
            &secrets,
        )
        .await;
    assert!(
        !blocked.status.success(),
        "a failed revoke blocks the removal"
    );
    let message = stderr(&blocked);
    assert!(message.contains(&base), "the refusal names the server");
    assert!(message.contains("--force"));
    assert!(
        home.account("remove-blocked").await.is_some(),
        "the account is kept"
    );

    // ...unless --force, which prints the revoke command to run later.
    let forced = home
        .run(
            &["credentials", "remove", "remove-blocked", "--force"],
            &mut log,
            &secrets,
        )
        .await;
    assert!(forced.status.success(), "--force removes anyway");
    assert!(
        stderr(&forced).contains("ah credentials email-forwarding revoke remove-blocked --server")
    );
    assert!(home.account("remove-blocked").await.is_none());
}

// ---------------------------------------------------------------------------
// Credential-Automation M23 part T2C: the fallbacks
// ---------------------------------------------------------------------------

const STRANGER_KEY: &str = "lm-cli-stranger-key-7e1d";
const STRANGER: &str = "cli-stranger";

/// A server with the test's user and a second one (another owner).
async fn start_server_two_users(dir: &Path) -> Replica {
    let database = dir.join("cli-server-two.sqlite").display().to_string();
    Box::pin(Replica::start(&ServerSetup::single_user(
        &database,
        &[(KEY, USER), (STRANGER_KEY, STRANGER)],
    )))
    .await
}

/// Run `ah args…` to completion with extra environment.
async fn run_with_env(
    home: &ClientHome,
    args: &[&str],
    env: &[(&str, &str)],
    log: &mut TestLog,
    secrets: &[String],
) -> Output {
    let mut cmd = home.command(args);
    for (name, value) in env {
        cmd.env(name, value);
    }
    let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("run ah");
    record(log, args, &output, secrets);
    output
}

/// The operator's terminal, scripted (header: Fakes): records every prompt
/// and answers "y" (or `answer`), after `on_ask` has done what the operator
/// would (requested the sign-in mail, sent the check mail).
struct ScriptedTerminal {
    on_ask: Box<dyn Fn(&str) + Send + Sync>,
    answer: Box<dyn Fn(&str) -> String + Send + Sync>,
    questions: std::sync::Mutex<Vec<String>>,
}

impl ScriptedTerminal {
    fn new(on_ask: impl Fn(&str) + Send + Sync + 'static) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            on_ask: Box::new(on_ask),
            answer: Box::new(|_| "y".to_string()),
            questions: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn questions(&self) -> Vec<String> {
        self.questions.lock().unwrap().clone()
    }
}

impl ah_cli::credentials::email_forwarding_agent::OperatorTerminal for ScriptedTerminal {
    fn interactive(&self) -> bool {
        true
    }

    fn show(&self, _line: &str) {}

    fn ask(&self, question: &str, _yes_no: bool) -> Option<String> {
        self.questions.lock().unwrap().push(question.to_string());
        (self.on_ask)(question);
        Some((self.answer)(question))
    }
}

fn operator(
    terminal: &std::sync::Arc<ScriptedTerminal>,
) -> ah_cli::credentials::email_forwarding_agent::TerminalOperator {
    ah_cli::credentials::email_forwarding_agent::TerminalOperator::new(terminal.clone())
}

/// The probes' timings for a hermetic run.
fn fast_probes() -> ah_credentials::forwarding_setup::gate::ProbeConfig {
    ah_credentials::forwarding_setup::gate::ProbeConfig {
        probe_timeout: Duration::from_secs(3),
        negative_window: Duration::from_secs(1),
        poll_interval: Duration::from_millis(100),
    }
}

/// The text between `after` and `before` in a prompt.
fn between(text: &str, after: &str, before: &str) -> String {
    let start = text.find(after).expect("the prompt names it") + after.len();
    let end = text[start..].find(before).expect("the prompt names it") + start;
    text[start..end].to_string()
}

/// What a command run on a pty did.
#[cfg(unix)]
struct PtyRun {
    status: std::process::ExitStatus,
    /// Everything the command wrote to the terminal (and the terminal's
    /// echo of the Enter the test typed).
    terminal: Vec<u8>,
    stderr: String,
}

/// Run `cmd` with a new pty as its controlling terminal, stdin and stdout
/// (stderr piped), press Enter once it has written an OSC 52 clipboard
/// sequence, and collect what it wrote. Panics after 60 seconds.
#[cfg(unix)]
fn run_on_pty(mut cmd: Command) -> PtyRun {
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;

    let pty = nix::pty::openpty(None, None).expect("openpty");
    let slave = std::fs::File::from(pty.slave);
    cmd.stdin(Stdio::from(slave.try_clone().expect("dup")))
        .stdout(Stdio::from(slave.try_clone().expect("dup")))
        .stderr(Stdio::piped());
    // SAFETY: only async-signal-safe calls between fork and exec: a new
    // session, and the pty (stdin) as its controlling terminal, so the
    // command can open /dev/tty for the clipboard query.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn ah on a pty");
    // The command keeps its copies of the slave until it is dropped; the
    // master reads EOF (EIO) only once no slave descriptor is left here.
    drop(cmd);
    drop(slave);
    let mut master = std::fs::File::from(pty.master);
    let collected = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let reader = {
        let collected = collected.clone();
        let mut master = master.try_clone().expect("dup");
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            // EIO once the last slave descriptor is closed.
            while let Ok(n) = master.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                collected.lock().unwrap().extend_from_slice(&buffer[..n]);
            }
        })
    };
    let mut stderr_pipe = child.stderr.take().expect("stderr");
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr_pipe.read_to_string(&mut text);
        text
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    // A set sequence: `ESC ] 52 ; c ;` followed by data, not `?` or `!`.
    let copied = |bytes: &[u8]| {
        bytes
            .windows(8)
            .any(|w| w.starts_with(b"\x1b]52;c;") && !matches!(w[7], b'?' | b'!'))
    };
    while !copied(&collected.lock().unwrap()) {
        assert!(
            std::time::Instant::now() < deadline,
            "no OSC 52 sequence on the terminal"
        );
        if child.try_wait().expect("wait").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Enter ends the 60-second wait.
    let _ = master.write_all(b"\n");
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "ah did not finish after Enter"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let stderr = stderr_reader.join().expect("stderr");
    drop(master);
    reader.join().expect("reader");
    let terminal = collected.lock().unwrap().clone();
    PtyRun {
        status,
        terminal,
        stderr,
    }
}

/// CM5 Fallbacks (T2C): `setup --mode manual` resolves `--sender-profile`,
/// prints the address once on its own line and, per `--provider`, the
/// settings page, steps and filter text from the provider's label table,
/// each recipe ending with "do not forward all mail"; `--json` adds the
/// `filter` object; `--copy` writes OSC 52 only to a terminal and the
/// address reaches no log; the registrations stay `active`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_manual_mode_prints_provider_filter_recipe() {
    use ah_credentials::forwarding_setup::manual::DO_NOT_FORWARD_ALL;

    let mut log = TestLog::new("manual-mode-provider-filter-recipe");
    let home = ClientHome::new();
    let server = start_server(&home.root).await;
    home.add_server(&server.base, &mut log).await;
    let owner = server.api_key(KEY);
    let mut secrets: Vec<String> = Vec::new();
    let setup = |account: &str, extra: &[&str]| -> Vec<String> {
        let mut args: Vec<String> = [
            "credentials",
            "email-forwarding",
            "setup",
            account,
            "--mode",
            "manual",
            "--server",
            SERVER_NAME,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.extend(extra.iter().map(|s| s.to_string()));
        args
    };

    // Refused before anything exists.
    home.add_account("manual-refused").await;
    for (extra, expected) in [
        (&["--via", "api"][..], "need --mode playbook"),
        (&["--provider", "nosuch"][..], "invalid value"),
        (
            &["--sender-profile", "google-forwarding-confirmation"][..],
            "forwarding-confirmation profile",
        ),
        (
            &["--sender-profile", "nosuch"][..],
            "unknown sender profile",
        ),
        (
            &["--accept-whole-mailbox-read"][..],
            "need --mode imap-read",
        ),
    ] {
        let args = setup("manual-refused", extra);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let refused = home.run(&args, &mut log, &[]).await;
        assert!(!refused.status.success(), "{extra:?}");
        assert!(
            stderr(&refused).contains(expected),
            "{expected}: {}",
            stderr(&refused)
        );
    }
    for (args, expected) in [
        (
            vec![
                "credentials",
                "email-forwarding",
                "setup",
                "manual-refused",
                "--mode",
                "playbook",
                "--provider",
                "other",
                "--server",
                SERVER_NAME,
            ],
            "--provider other has no playbook",
        ),
        (
            vec![
                "credentials",
                "email-forwarding",
                "setup",
                "manual-refused",
                "--mode",
                "playbook",
                "--provider",
                "gmail",
                "--copy",
                "--server",
                SERVER_NAME,
            ],
            "--copy needs --mode manual",
        ),
    ] {
        let refused = home.run(&args, &mut log, &[]).await;
        assert!(!refused.status.success());
        assert!(stderr(&refused).contains(expected), "{}", stderr(&refused));
    }
    owner
        .get("manual-refused")
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");

    // Each provider's recipe, in its own labels.
    let cases: [(&str, &[&str]); 7] = [
        (
            "gmail",
            &[
                "from:(mail.anthropic.com)",
                "Action: Forward it to",
                "\"Create a new filter\"",
                "\"Add a forwarding address\"",
                "Settings page: https://mail.google.com/mail/u/0/#settings/filters",
            ],
        ),
        (
            "google-workspace",
            &["from:(mail.anthropic.com)", "Action: Forward it to"],
        ),
        (
            "outlook",
            &[
                "Condition: Sender address includes @mail.anthropic.com",
                "Action: Redirect to",
                "\"Add new rule\"",
                "outlook.office.com",
            ],
        ),
        (
            "fastmail",
            &[
                "Condition: From contains @mail.anthropic.com",
                "Action: Send a copy to",
                "\"Create rule\"",
            ],
        ),
        (
            "proton",
            &[
                "Condition: the sender contains @mail.anthropic.com",
                "paid Proton plan",
                "end-to-end encryption",
                "\"Add forwarding rule\"",
            ],
        ),
        (
            "yahoo",
            &[
                "Condition: From contains @mail.anthropic.com",
                "Never turn on Mailboxes → Forwarding",
                "use another fallback",
            ],
        ),
        (
            "other",
            &[
                "Condition: sender contains @mail.anthropic.com",
                "redirect the original message",
                "Leave forwarding of all mail",
            ],
        ),
    ];
    for (provider, expected) in cases {
        let account = format!("manual-{provider}");
        home.add_account(&account).await;
        let args = setup(&account, &["--provider", provider]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut cmd = home.command(&args);
        let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
            .await
            .expect("join")
            .expect("setup");
        let text = stdout(&output);
        let address = address_in(&text);
        secrets.push(token_of(&address));
        secrets.push(address.clone());
        record(&mut log, &args, &output, &secrets);
        assert!(output.status.success(), "{provider}: {}", stderr(&output));
        assert_eq!(
            text.matches(address.as_str()).count(),
            1,
            "{provider}: once"
        );
        assert!(
            text.lines().any(|line| line.trim() == address),
            "{provider}: the address is alone on its line"
        );
        for needle in expected {
            assert!(text.contains(needle), "{provider}: {needle:?}");
        }
        let last_step = text
            .lines()
            .rfind(|l| {
                l.trim_start().split_once(". ").is_some_and(|(n, _)| n.parse::<u32>().is_ok())
            })
            .unwrap_or_default();
        assert!(
            last_step.ends_with(DO_NOT_FORWARD_ALL),
            "{provider}: {last_step}"
        );
        assert!(text.contains(&format!("email-forwarding verify {account}")));
        // Open decision 4: a manual registration stays active.
        assert_eq!(owner.get(&account).await.body["channelState"], "active");
    }

    // --sender-profile: the profile's two domains give two conditions.
    for (provider, expected) in [
        (
            "outlook",
            "Sender address includes @tm.openai.com or @openai.com",
        ),
        ("gmail", "from:(tm.openai.com OR openai.com)"),
        (
            "proton",
            "the sender contains @tm.openai.com or the sender contains @openai.com",
        ),
    ] {
        let account = format!("manual-openai-{provider}");
        home.add_account(&account).await;
        let args = setup(
            &account,
            &["--provider", provider, "--sender-profile", "openai"],
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut cmd = home.command(&args);
        let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
            .await
            .expect("join")
            .expect("setup");
        let address = address_in(&stdout(&output));
        secrets.push(token_of(&address));
        secrets.push(address);
        record(&mut log, &args, &output, &secrets);
        assert!(output.status.success());
        assert!(
            stdout(&output).contains(expected),
            "{provider}: {}",
            stdout(&output)
        );
        assert!(
            !stdout(&output).contains("mail.anthropic.com"),
            "only the requested profile"
        );
    }

    // --json: one document, the address fields and the `filter` object.
    home.add_account("manual-json").await;
    let mut args = vec!["credentials".to_string(), "--json".to_string()];
    args.extend(
        setup(
            "manual-json",
            &["--provider", "fastmail", "--sender-profile", "openai"],
        )
        .into_iter()
        .skip(1),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut cmd = home.command(&args);
    let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("setup --json");
    let documents: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<serde_json::Value>()
        .collect::<Result<_, _>>()
        .expect("stdout holds only JSON");
    let address = documents[0]["address"].as_str().unwrap_or_default().to_string();
    secrets.push(token_of(&address));
    secrets.push(address.clone());
    record(&mut log, &args, &output, &secrets);
    assert!(output.status.success());
    assert_eq!(documents.len(), 1);
    let filter = &documents[0]["filter"];
    assert_eq!(filter["provider"], "fastmail");
    assert_eq!(
        filter["senderDomains"],
        serde_json::json!(["tm.openai.com", "openai.com"])
    );
    assert_eq!(
        filter["filterText"],
        "From contains @tm.openai.com; From contains @openai.com"
    );
    assert_eq!(filter["actionText"], "Send a copy to");
    assert_eq!(
        filter["settingsUrl"],
        "https://app.fastmail.com/settings/filters"
    );
    let steps = filter["steps"].as_array().expect("steps");
    assert_eq!(
        steps.last().and_then(|s| s.as_str()),
        Some(DO_NOT_FORWARD_ALL)
    );
    assert!(
        !filter.to_string().contains(&address),
        "the recipe never holds the address"
    );

    // --copy: stdout is not a terminal here, so no OSC 52 is written.
    home.add_account("manual-copy").await;
    let args = setup("manual-copy", &["--copy"]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut cmd = home.command(&args);
    let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("setup --copy");
    let address = address_in(&stdout(&output));
    secrets.push(token_of(&address));
    secrets.push(address.clone());
    record(&mut log, &args, &output, &secrets);
    assert!(output.status.success());
    assert!(
        !output.stdout.windows(4).any(|w| w == b"\x1b]52"),
        "no OSC 52 to a pipe"
    );
    assert!(stderr(&output).contains("not a terminal, so nothing was copied"));
    assert!(!stderr(&output).contains(&address));

    // --copy on a real terminal: a pty that is the command's controlling
    // terminal, stdin and stdout.
    #[cfg(unix)]
    {
        use ah_cli::credentials::email_forwarding_manual::Osc52;

        home.add_account("manual-copy-tty").await;
        let args = setup("manual-copy-tty", &["--copy"]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let cmd = home.command(&args);
        let run = tokio::task::spawn_blocking(move || run_on_pty(cmd)).await.expect("join");
        let terminal = String::from_utf8_lossy(&run.terminal).into_owned();
        let address = address_in(&terminal);
        secrets.push(token_of(&address));
        secrets.push(address.clone());
        // The OSC 52 sequence carries the address base64-encoded.
        let set = Osc52::set(&address);
        secrets.push(set.trim_start_matches("\x1b]52;c;").trim_end_matches('\x07').to_string());
        log.record(format!(
            "$ ah {} (on a pty)\nstatus={:?}\n--- terminal ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            run.status.code(),
            redact(&terminal, &secrets).escape_debug(),
            redact(&run.stderr, &secrets),
        ));
        assert!(run.status.success(), "{}", run.stderr);
        assert_eq!(
            terminal.matches(address.as_str()).count(),
            1,
            "the address is printed once"
        );
        let at = |needle: &str| terminal.find(needle).unwrap_or_else(|| panic!("{needle:?}"));
        assert_eq!(terminal.matches(set.as_str()).count(), 1, "copied once");
        // After Enter: the clipboard is asked for (on the controlling
        // terminal), nobody answers, so it is cleared.
        assert!(
            at(&set) < at(Osc52::query()) && at(Osc52::query()) < at(Osc52::clear()),
            "set, query, clear"
        );
        assert!(run.stderr.contains("Copied the address to the clipboard (OSC 52"));
        assert!(run.stderr.contains("Cleared the clipboard."));
        assert!(!run.stderr.contains(&address));
    }

    // No client file or log holds an address or its token.
    for entry in walk(&home.root) {
        let content =
            String::from_utf8_lossy(&std::fs::read(&entry).unwrap_or_default()).into_owned();
        for secret in &secrets {
            assert!(
                !content.contains(secret.as_str()),
                "{} holds a login address",
                entry.display()
            );
        }
    }
}

/// CM5 Fallbacks (T2C): `verify` on a `pending-verification` mailbox runs
/// the positive and negative probes after the operator confirms the
/// expected rule and activates it; a failed probe leaves it pending;
/// `activate` without a verification record, by another owner, or with a
/// record whose probes did not pass is refused; `--mode manual` and
/// `--mode playbook` registrations stay `active` (open decision 4), and
/// `verify` re-verifies one without an activation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_email_forwarding_verify_activates_after_probes() {
    use ah_cli::credentials::email_forwarding::{
        LoginMailboxClient, LoginMailboxClientError, ServerAuth,
    };
    use ah_cli::credentials::email_forwarding_manual::{VerifyPlan, run_verify};
    use ah_credentials::forwarding_setup::SetupCancel;
    use login_mailboxes_support::CHECK_SENDER;

    let mut log = TestLog::new("email-forwarding-verify-activates");
    let home = ClientHome::new();
    let server = std::sync::Arc::new(start_server_two_users(&home.root).await);
    home.add_server(&server.base, &mut log).await;
    let owner = server.api_key(KEY);
    let client =
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.into())).expect("client");
    let stranger = LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(STRANGER_KEY.into()))
        .expect("client");
    let handle = tokio::runtime::Handle::current();
    let plan = VerifyPlan {
        sender_profiles: vec!["claude".into()],
        sender_domains: vec![CLAUDE_SENDER.into()],
        account_email: Some("alice@mail.example.test".into()),
        probes: fast_probes(),
    };

    // The command needs a terminal (stdin is not one here), and checks its
    // options first.
    home.add_account("verify-cli").await;
    for (extra, expected) in [
        (&[][..], "verify needs a terminal"),
        (
            &["--probe-timeout-seconds", "5"][..],
            "--probe-timeout-seconds",
        ),
        (
            &["--vault-passphrase", "x"][..],
            "--vault-passphrase needs --imap-read",
        ),
    ] {
        let mut args = vec!["credentials", "email-forwarding", "verify", "verify-cli"];
        args.extend_from_slice(extra);
        let refused = home.run(&args, &mut log, &[]).await;
        assert!(!refused.status.success());
        assert!(stderr(&refused).contains(expected), "{}", stderr(&refused));
    }

    // A mailbox a failed Tier-2 setup left pending.
    let account = "verify-pending";
    let created = client
        .create_in_state(account, None, Some("pending-verification"))
        .await
        .expect("create pending");
    let address = created.address.clone();
    let secrets = vec![address.clone(), token_of(&address)];
    let state = || async { owner.get(account).await.body["channelState"].clone() };
    assert_eq!(state().await, "pending-verification");
    let deliver_login = {
        let (server, address, handle) = (server.clone(), address.clone(), handle.clone());
        move || {
            let outcome = handle
                .block_on(server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &address));
            assert_eq!(outcome, "delivered");
        }
    };

    // The operator rejects the expected rule: nothing is opened.
    let mut rejecting = ScriptedTerminal::new(|_| {});
    std::sync::Arc::get_mut(&mut rejecting).expect("unique").answer = Box::new(|_| "n".to_string());
    let outcome = run_verify(
        &plan,
        &client,
        account,
        &operator(&rejecting),
        &SetupCancel::new(),
    )
    .await
    .expect("verify");
    assert_eq!(outcome.value["error"], "operator-rejected-rule");
    assert!(rejecting.questions()[0].contains("forward only mail from mail.anthropic.com"));
    assert!(owner.get(account).await.body["pendingLogin"].is_null());

    // The probe mail never arrives: the positive probe fails, still pending.
    let silent = ScriptedTerminal::new(|_| {});
    let outcome = run_verify(
        &plan,
        &client,
        account,
        &operator(&silent),
        &SetupCancel::new(),
    )
    .await
    .expect("verify");
    log.record(format!("timed out: {}", outcome.value));
    assert_eq!(outcome.value["action"], "verify-failed");
    assert_eq!(outcome.value["error"], "delivery-probe-failed");
    assert_eq!(
        outcome.value["gate"]["positiveProbe"]["reason"],
        "timed-out"
    );
    assert!(outcome.error.is_some());
    assert!(silent.questions().iter().any(|q| q.starts_with("Delivery check:")));
    assert_eq!(state().await, "pending-verification");

    // Mail from another sender reaches the login mailbox in the negative
    // window: the rule is not sender-scoped, still pending.
    let leaky = {
        let (server, address, handle, deliver_login) = (
            server.clone(),
            address.clone(),
            handle.clone(),
            deliver_login.clone(),
        );
        ScriptedTerminal::new(move |question| {
            if question.starts_with("Delivery check:") {
                deliver_login();
            } else if question.starts_with("Negative check:") {
                let subject = between(question, "the subject\n  ", "\nand the body\n  ");
                let body = between(question, "\nand the body\n  ", "\nHave you sent it?");
                let mail = inbound_email_support::dkim_sign(
                    &inbound_email_support::unsigned_message(
                        &format!("someone@{CHECK_SENDER}"),
                        &subject,
                        &body,
                    ),
                    CHECK_SENDER,
                );
                handle.block_on(server.deliver(&mail, &address));
            }
        })
    };
    let outcome = run_verify(
        &plan,
        &client,
        account,
        &operator(&leaky),
        &SetupCancel::new(),
    )
    .await
    .expect("verify");
    log.record(format!("leaky: {}", outcome.value));
    assert_eq!(outcome.value["error"], "negative-probe-arrived");
    assert_eq!(outcome.value["gate"]["positiveProbe"]["outcome"], "passed");
    assert_eq!(
        outcome.value["gate"]["negativeProbe"]["reason"],
        CHECK_SENDER
    );
    assert_eq!(state().await, "pending-verification");
    owner
        .open(account, "claude")
        .await
        .refused(StatusCode::CONFLICT, "channel-not-active");

    // Both probes pass: the mailbox is activated, and logins open.
    let scoped = {
        let deliver_login = deliver_login.clone();
        ScriptedTerminal::new(move |question| {
            if question.starts_with("Delivery check:") {
                deliver_login();
            }
        })
    };
    let outcome = run_verify(
        &plan,
        &client,
        account,
        &operator(&scoped),
        &SetupCancel::new(),
    )
    .await
    .expect("verify");
    log.record(format!("verified: {}", outcome.value));
    assert!(outcome.error.is_none(), "{}", outcome.value);
    assert_eq!(outcome.value["action"], "verified");
    assert_eq!(outcome.value["gate"]["operatorConfirmed"], true);
    assert_eq!(outcome.value["gate"]["negativeProbe"]["outcome"], "passed");
    assert_eq!(outcome.value["gate"]["activation"], "activated");
    assert_eq!(outcome.value["gate"]["channelState"], "active");
    let questions = scoped.questions();
    let order: Vec<usize> = [
        "Agent Harbor cannot read",
        "Delivery check:",
        "Negative check:",
    ]
    .iter()
    .map(|p| questions.iter().position(|q| q.starts_with(p)).expect("asked"))
    .collect();
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "rule, then probes: {questions:?}"
    );
    assert_eq!(state().await, "active");
    owner.open(account, "claude").await.expect(StatusCode::CREATED);
    let document = outcome.value.to_string();
    for secret in &secrets {
        assert!(
            !document.contains(secret.as_str()),
            "the report holds the address"
        );
    }

    // `activate` refusals: no record, a record whose probes did not pass,
    // another owner.
    let refusals = "verify-refusals";
    client
        .create_in_state(refusals, None, Some("pending-verification"))
        .await
        .expect("create pending");
    owner
        .call(
            reqwest::Method::POST,
            &format!("/{refusals}/activate"),
            Some(serde_json::json!({})),
        )
        .await
        .refused(StatusCode::BAD_REQUEST, "invalid-request");
    let now = chrono::Utc::now();
    let verification =
        |mode: &str, positive: &str| ah_rest_api_contract::ActivateLoginMailboxRequest {
            mode: mode.to_string(),
            sender_profiles: vec!["claude".into()],
            confirmation_sender_domain: None,
            rule_digest: "a".repeat(64),
            operator_confirmed: true,
            positive_probe: ah_rest_api_contract::PositiveProbeRecord {
                nonce: uuid::Uuid::now_v7(),
                outcome: positive.to_string(),
                opened_at: now,
                completed_at: now,
            },
            negative_probe: ah_rest_api_contract::NegativeProbeRecord {
                check_nonce: "0123456789ab".into(),
                sent_by: "operator".into(),
                sent_at: now,
                confirmed_at: now,
                window_ended_at: now,
                outcome: "passed".into(),
            },
            started_at: now,
            completed_at: now,
        };
    let refused = |result: Result<_, LoginMailboxClientError>| match result {
        Err(LoginMailboxClientError::Problem { status, code, .. }) => (status, code),
        other => panic!("not refused: {other:?}"),
    };
    assert_eq!(
        refused(
            client
                .activate(refusals, &verification("verify", "delivery-probe-failed"))
                .await
        ),
        (400, "verification-incomplete".to_string())
    );
    assert_eq!(
        refused(client.activate(refusals, &verification("manual", "passed")).await),
        (400, "verification-incomplete".to_string())
    );
    // A passing-looking record for a probe this server never saw taken.
    assert_eq!(
        refused(client.activate(refusals, &verification("verify", "passed")).await),
        (409, "verification-failed".to_string())
    );
    assert_eq!(
        refused(stranger.activate(refusals, &verification("verify", "passed")).await),
        (404, "login-mailbox-not-found".to_string())
    );
    assert_eq!(
        owner.get(refusals).await.body["channelState"],
        "pending-verification"
    );

    // Open decision 4: --mode manual and --mode playbook registrations are
    // active; `verify` re-verifies one by delivery without an activation.
    home.add_account("verify-manual").await;
    let args = [
        "credentials",
        "email-forwarding",
        "setup",
        "verify-manual",
        "--mode",
        "manual",
        "--server",
        SERVER_NAME,
    ];
    let mut cmd = home.command(&args);
    let manual = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("setup");
    let manual_address = address_in(&stdout(&manual));
    record(
        &mut log,
        &args,
        &manual,
        &[manual_address.clone(), token_of(&manual_address)],
    );
    assert!(manual.status.success());
    assert_eq!(
        owner.get("verify-manual").await.body["channelState"],
        "active"
    );
    let reverify = {
        let (server, handle) = (server.clone(), handle.clone());
        let manual_address = manual_address.clone();
        ScriptedTerminal::new(move |question| {
            if question.starts_with("Delivery check:") {
                handle.block_on(
                    server.deliver(&login_mail(CLAUDE_SENDER, &fresh_link()), &manual_address),
                );
            }
        })
    };
    let outcome = run_verify(
        &plan,
        &client,
        "verify-manual",
        &operator(&reverify),
        &SetupCancel::new(),
    )
    .await
    .expect("verify");
    assert!(outcome.error.is_none(), "{}", outcome.value);
    assert_eq!(outcome.value["gate"]["activation"], "already-active");
    assert_eq!(
        owner.get("verify-manual").await.body["channelState"],
        "active"
    );

    home.add_account("verify-playbook").await;
    let empty_token = home.root.join("empty-token");
    std::fs::write(&empty_token, "").expect("write");
    let empty_token = empty_token.to_string_lossy().into_owned();
    let args = [
        "credentials",
        "email-forwarding",
        "setup",
        "verify-playbook",
        "--mode",
        "playbook",
        "--provider",
        "gmail",
        "--via",
        "api",
        "--gmail-access-token-file",
        &empty_token,
        "--server",
        SERVER_NAME,
    ];
    let mut cmd = home.command(&args);
    let playbook = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("setup");
    let playbook_address = address_in(&stdout(&playbook));
    record(
        &mut log,
        &args,
        &playbook,
        &[playbook_address.clone(), token_of(&playbook_address)],
    );
    assert!(
        !playbook.status.success(),
        "the empty token fails the playbook"
    );
    assert_eq!(
        owner.get("verify-playbook").await.body["channelState"],
        "active"
    );
}

/// CM5 Fallbacks (T2C): `--mode imap-read` without
/// `--accept-whole-mailbox-read` is refused before anything is stored; with
/// it, the app password (from a file, never echoed) is validated and sealed
/// in the vault, local only; against an IMAP server holding unrelated mail,
/// a look-alike-domain mail, forged and old sign-in mail and the login mail,
/// the inbox connects only while a pending login is open, uses EXAMINE,
/// searches SINCE + FROM the profile domains only, fetches at most three
/// matches with BODY.PEEK[], changes no flag, and the authenticator consumes
/// the login mail once after DKIM and correlation; plaintext to a
/// non-loopback host is refused; `revoke` deletes the factor and prints the
/// provider-side revocation hint; the audit holds counts only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_imap_read_fallback_requires_consent_and_reads_only_scoped_mail() {
    use ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator;
    use ah_cli::credentials::email_forwarding_imap::{
        IMAP_FACTOR_LABEL, ImapLoginLinkInbox, RecordingImapReadAudit, load_factor,
        verify_imap_read,
    };
    use ah_credentials::email_link::{EmailLinkAuthenticator, RecordingEmailLinkAudit};
    use ah_credentials::two_factor::{
        AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink, VaultTwoFactorStore,
    };
    use fake_imap::FakeImapServer;
    use inbound_email_support::{DKIM_SELECTOR, FixtureDns, dkim_key_record};
    use std::sync::Arc;

    const IMAP_USER: &str = "alice@mail.example.test";
    const IMAP_PASSWORD: &str = "fixture-app-password-5c1e";
    const PASSPHRASE: &str = "fixture-vault-passphrase";
    const LOOKALIKE: &str = "mail-anthropic.example.test";

    let mut log = TestLog::new("imap-read-fallback");
    let home = ClientHome::new();
    let account = "imap-alice";
    home.add_account(account).await;
    let imap = FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    let port = imap.port.to_string();
    let password_file = home.root.join("imap-app-password");
    std::fs::write(&password_file, format!("{IMAP_PASSWORD}\n")).expect("write the password file");
    let password_file = password_file.to_string_lossy().into_owned();
    let secrets = vec![IMAP_PASSWORD.to_string(), PASSPHRASE.to_string()];
    let env = [("AH_VAULT_PASSPHRASE", PASSPHRASE)];
    let factor_dir = home.ah_home().join("credentials/keys").join(account).join("two-factor");
    let base = |extra: &[&str]| -> Vec<String> {
        let mut args: Vec<String> = [
            "credentials",
            "email-forwarding",
            "setup",
            account,
            "--mode",
            "imap-read",
            "--imap-user",
            IMAP_USER,
            "--imap-password-file",
            &password_file,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.extend(extra.iter().map(|s| s.to_string()));
        args
    };

    // Refused before anything is stored: no consent; plaintext off loopback.
    for (extra, expected) in [
        (
            vec![
                "--imap-host",
                "127.0.0.1",
                "--imap-port",
                &port,
                "--imap-tls",
                "none",
            ],
            "needs --accept-whole-mailbox-read",
        ),
        (
            vec![
                "--accept-whole-mailbox-read",
                "--imap-host",
                "imap.mail.example.test",
                "--imap-tls",
                "none",
            ],
            "accepted only for a loopback server",
        ),
        (
            vec![
                "--accept-whole-mailbox-read",
                "--imap-host",
                "127.0.0.1",
                "--imap-port",
                &port,
                "--imap-tls",
                "none",
                "--provider",
                "gmail",
            ],
            "--mode imap-read takes only",
        ),
        (
            vec![
                "--accept-whole-mailbox-read",
                "--imap-host",
                "127.0.0.1",
                "--imap-port",
                &port,
                "--imap-tls",
                "none",
                "--server",
                "cli-test-server",
            ],
            "--mode imap-read takes only",
        ),
    ] {
        let args = base(&extra);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let refused = run_with_env(&home, &args, &env, &mut log, &secrets).await;
        assert!(!refused.status.success());
        assert!(
            stderr(&refused).contains(expected),
            "{expected}: {}",
            stderr(&refused)
        );
        assert!(!factor_dir.exists(), "nothing is stored");
    }
    assert!(imap.state.sessions().is_empty(), "nothing connected");

    // With consent: one LOGIN / LOGOUT, then sealed (local only).
    let mut args = vec!["credentials".to_string(), "--json".to_string()];
    args.extend(
        base(&[
            "--accept-whole-mailbox-read",
            "--imap-host",
            "127.0.0.1",
            "--imap-port",
            &port,
            "--imap-tls",
            "none",
            "--imap-folder",
            "Spam",
        ])
        .into_iter()
        .skip(1),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let set_up = run_with_env(&home, &args, &env, &mut log, &secrets).await;
    assert!(set_up.status.success(), "{}", stderr(&set_up));
    let document: serde_json::Value =
        serde_json::from_slice(&set_up.stdout).expect("one JSON document");
    assert_eq!(document["channelState"], "pending-verification");
    assert_eq!(document["negativeProbe"], "not-applicable");
    assert_eq!(document["synced"], false);
    assert_eq!(document["folders"], serde_json::json!(["INBOX", "Spam"]));
    assert!(
        stderr(&set_up).contains("NOT least privilege"),
        "the risks are printed"
    );
    for output in [stdout(&set_up), stderr(&set_up)] {
        assert!(
            !output.contains(IMAP_PASSWORD),
            "the password is never echoed"
        );
    }
    let sealed =
        std::fs::read(factor_dir.join(format!("{IMAP_FACTOR_LABEL}.enc"))).expect("sealed");
    assert!(
        !String::from_utf8_lossy(&sealed).contains(IMAP_PASSWORD),
        "sealed, not plain"
    );
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(factor_dir.join(format!("{IMAP_FACTOR_LABEL}.meta.json"))).expect("meta"),
    )
    .expect("meta json");
    assert_eq!(meta["kind"], IMAP_FACTOR_LABEL);
    assert_eq!(meta["local_only"], true, "operator decision 8: not synced");
    let lines = |state: &fake_imap::FakeImapState| -> Vec<String> {
        state.commands().into_iter().map(|c| c.line).collect()
    };
    let setup_lines = lines(&imap.state);
    assert!(
        setup_lines
            .iter()
            .all(|l| l.contains("LOGIN <credentials>") || l.contains("LOGOUT")),
        "the check only logs in and out: {setup_lines:?}"
    );

    // The mailbox: unrelated mail, a look-alike sender, forged and old
    // sign-in mail.
    let now = chrono::Utc::now();
    let unrelated = imap.state.inject_message(
        inbound_email_support::unsigned_message(
            "bob@friends.example.test",
            "Lunch on Friday",
            "See you then.",
        )
        .as_bytes(),
    );
    let lookalike = imap.state.inject_message(
        inbound_email_support::dkim_sign(
            &inbound_email_support::unsigned_message(
                &format!("no-reply@{LOOKALIKE}"),
                LOGIN_SUBJECT,
                &format!("Click {} to sign in.", fresh_link()),
            ),
            LOOKALIKE,
        )
        .as_bytes(),
    );
    let old = imap.state.inject_message_at(
        "INBOX",
        login_mail(CLAUDE_SENDER, &fresh_link()).as_bytes(),
        now - chrono::Duration::days(4),
    );
    let earlier = imap.state.inject_message(login_mail(CLAUDE_SENDER, &fresh_link()).as_bytes());

    let dns = Arc::new(FixtureDns::default());
    for sender in [CLAUDE_SENDER, LOOKALIKE] {
        dns.publish(
            &format!("{DKIM_SELECTOR}._domainkey.{sender}"),
            &dkim_key_record(),
        );
    }
    let store = VaultTwoFactorStore::new(home.credentials_config(), PASSPHRASE);
    let (factor, verified) = load_factor(&store, account).await.expect("load the factor");
    assert!(!verified, "pending verification until the probe");
    let audit = Arc::new(RecordingImapReadAudit::default());
    let inbox = ImapLoginLinkInbox::new(
        account,
        factor,
        None,
        InboundMailAuthenticator::new(dns.clone()),
        audit.clone(),
        false,
    );

    // No pending login: nothing connects.
    let connections = imap.state.sessions().len();
    let mut policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
    policy.set_account(account, AutonomyLevel::PlusEmail);
    let requests = RecordingLoginRequestSink::new();
    let link_audit = RecordingEmailLinkAudit::new();
    assert!(
        EmailLinkAuthenticator::new(account, &inbox, &policy, &requests, &link_audit)
            .resolve(chrono::Utc::now())
            .await
            .is_err()
    );
    assert_eq!(
        imap.state.sessions().len(),
        connections,
        "no connection without a pending login"
    );
    // Pending verification: a login is not opened.
    assert!(
        inbox
            .open_pending("claude", None, ah_credentials::PendingLoginPurpose::Login)
            .await
            .is_err()
    );
    assert_eq!(imap.state.sessions().len(), connections);

    // The positive probe: the operator requests the sign-in mail; forged
    // mail from the login sender arrives after it (newer UIDs, fetched
    // first), so the first read fetches three forged mails and accepts none.
    let probe_uid = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let terminal = {
        let (state, probe_uid) = (imap.state.clone(), probe_uid.clone());
        ScriptedTerminal::new(move |question| {
            if question.starts_with("Delivery check:") {
                let mut uids = probe_uid.lock().unwrap();
                uids.push(
                    state.inject_message(login_mail(CLAUDE_SENDER, &fresh_link()).as_bytes()),
                );
                for _ in 0..4 {
                    uids.push(
                        state.inject_message(
                            inbound_email_support::unsigned_message(
                                &format!("no-reply@{CLAUDE_SENDER}"),
                                LOGIN_SUBJECT,
                                &format!("Click {} to sign in.", fresh_link()),
                            )
                            .as_bytes(),
                        ),
                    );
                }
            }
        })
    };
    let verified = verify_imap_read(
        &inbox,
        &store,
        account,
        &[CLAUDE_SENDER.to_string()],
        &operator(&terminal),
        &fast_probes(),
        Some(IMAP_USER),
    )
    .await
    .expect("the probe passes");
    log.record(format!("probe: {verified}"));
    assert_eq!(verified["gate"]["negativeProbe"], "not-applicable");
    assert_eq!(verified["gate"]["channelState"], "active");
    let probe_events = audit.events();
    log.record(format!("probe audit: {probe_events:?}"));
    assert!(
        probe_events.iter().all(|e| e.fetched <= 3),
        "at most three per read"
    );
    assert!(probe_events.iter().any(|e| e.outcome == "no-match" && e.fetched == 3));
    assert_eq!(
        probe_events.last().map(|e| e.outcome.as_str()),
        Some("probe-taken")
    );

    // Verified: a real login, the login mail in the spam folder.
    let (factor, verified) = load_factor(&store, account).await.expect("reload");
    assert!(verified);
    let inbox = ImapLoginLinkInbox::new(
        account,
        factor,
        None,
        InboundMailAuthenticator::new(dns.clone()),
        audit.clone(),
        true,
    );
    let before_login = imap.state.sessions().len();
    let pending = inbox
        .open_pending("claude", None, ah_credentials::PendingLoginPurpose::Login)
        .await
        .expect("open a login");
    assert_eq!(pending.sender_domains, [CLAUDE_SENDER]);
    let link = fresh_link();
    let login = imap.state.inject_message_at(
        "Spam",
        login_mail(CLAUDE_SENDER, &link).as_bytes(),
        chrono::Utc::now(),
    );
    let authenticator =
        EmailLinkAuthenticator::new(account, &inbox, &policy, &requests, &link_audit);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let resolved = loop {
        match authenticator.resolve(chrono::Utc::now()).await {
            Ok(resolved) => break resolved,
            Err(error) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the login mail was not taken: {error}"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    assert_eq!(
        resolved.url.as_deref(),
        Some(link.as_str()),
        "the login's own mail"
    );
    assert_eq!(resolved.sender_domain, CLAUDE_SENDER);
    assert_eq!(link_audit.len(), 1, "consumed once");
    let opened_for_login = imap.state.sessions().len() - before_login;
    assert_eq!(
        opened_for_login, 2,
        "one EXAMINE session per folder for the pending login"
    );
    // Consumed: the next take connects to nothing.
    assert!(authenticator.resolve(chrono::Utc::now()).await.is_err());
    assert_eq!(imap.state.sessions().len(), before_login + 2);
    assert_eq!(link_audit.len(), 1);

    // The server's log: EXAMINE only, scoped searches, BODY.PEEK[] of
    // matching UIDs only, no flag changed.
    let all = lines(&imap.state);
    log.record(format!("imap commands:\n{}", all.join("\n")));
    let verbs = |line: &str| line.split_whitespace().nth(1).unwrap_or("").to_ascii_uppercase();
    for line in &all {
        let verb = verbs(line);
        assert!(
            ["LOGIN", "LOGOUT", "EXAMINE", "UID"].contains(&verb.as_str()),
            "unexpected command {line}"
        );
        if verb == "UID" {
            let rest = line.splitn(3, ' ').nth(2).unwrap_or("");
            assert!(
                rest.starts_with("SEARCH SINCE ") && rest.ends_with("FROM \"mail.anthropic.com\"")
                    || rest.starts_with("FETCH ")
                        && rest.ends_with(" (UID INTERNALDATE BODY.PEEK[])"),
                "{line}"
            );
        }
    }
    assert!(all.iter().any(|l| l.contains("EXAMINE \"Spam\"") || l.contains("EXAMINE Spam")));
    let fetched: Vec<u32> = all
        .iter()
        .filter_map(|l| {
            l.split_once("UID FETCH ")
                .and_then(|(_, r)| r.split_whitespace().next()?.parse().ok())
        })
        .collect();
    let mut matching = probe_uid.lock().unwrap().clone();
    matching.extend([earlier, login]);
    assert!(
        fetched.iter().all(|uid| matching.contains(uid)),
        "only matching UIDs: {fetched:?}"
    );
    for uid in [unrelated, lookalike, old, earlier] {
        assert!(!fetched.contains(&uid), "UID {uid} was not fetched");
    }
    assert!(fetched.contains(&login));
    for uid in [unrelated, lookalike, old, earlier, login] {
        assert!(!imap.state.is_seen(uid), "UID {uid} kept its flags");
    }

    // The audit holds counts only.
    let audit_text = serde_json::to_string(&audit.events()).expect("audit");
    log.record(format!("audit: {audit_text}"));
    for forbidden in [
        link.as_str(),
        LOGIN_SUBJECT,
        IMAP_USER,
        IMAP_PASSWORD,
        "magic-link",
    ] {
        assert!(
            !audit_text.contains(forbidden),
            "the audit holds {forbidden}"
        );
    }
    assert!(
        audit
            .events()
            .iter()
            .any(|e| e.outcome == "consumed" && e.folders == ["INBOX", "Spam"])
    );

    // revoke: the factor is deleted; the provider-side hint is printed. No
    // login mailbox was set up, so no server is needed.
    let revoked = run_with_env(
        &home,
        &["credentials", "email-forwarding", "revoke", account],
        &[],
        &mut log,
        &secrets,
    )
    .await;
    assert!(revoked.status.success(), "{}", stderr(&revoked));
    assert!(stderr(&revoked).contains("Revoke the app password at your mail provider"));
    assert!(!factor_dir.join(format!("{IMAP_FACTOR_LABEL}.enc")).exists());
    assert!(!factor_dir.join(format!("{IMAP_FACTOR_LABEL}.meta.json")).exists());
    assert!(load_factor(&store, account).await.is_err());
}
