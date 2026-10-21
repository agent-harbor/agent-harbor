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
//!
//! Every fixture value is invented. The test log records the commands' output
//! with every address, token and link replaced by `<redacted>`.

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
        let output = tokio::task::spawn_blocking(move || cmd.output())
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
        let output = tokio::task::spawn_blocking(move || cmd.output())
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
    let waiting = tokio::task::spawn_blocking(move || child.wait_with_output());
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
    for (provider, expected) in [
        ("proton", "--proton-accept-e2ee-off"),
        ("fastmail", "no display the operator can see"),
        ("outlook", "--microsoft-account"),
        ("yahoo", "no display the operator can see"),
        ("gmail", "no display the operator can see"),
    ] {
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
        let refused = tokio::task::spawn_blocking(move || cmd.output())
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
    let json_setup = tokio::task::spawn_blocking(move || cmd.output())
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
    let setup = tokio::task::spawn_blocking(move || cmd.output())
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
    assert!(
        printed.contains("from:mail.anthropic.com"),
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
        let output = tokio::task::spawn_blocking(move || cmd.output())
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
