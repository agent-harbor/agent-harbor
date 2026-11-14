// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Claude setup token can be minted and refreshed from the account verbs
//! (`issues/2026-10-30-ah-cannot-mint-or-refresh-a-claude-setup-token-and-
//! credentials-reauth-replaces-a-setup-token-with-a-regular-login.org`):
//!
//! * `ah accounts add claude --method setup-token` mints through
//!   `claude setup-token` (the `ah credentials mint` code path) and stores a
//!   shared `LongLivedIssuedToken`;
//! * `ah credentials reauth <account>` picks its acquirer by the stored kind:
//!   a setup token is re-minted as a setup token, and a kind change needs
//!   `--allow-kind-change` and a warning;
//! * the registry kind and the sealed payload's classification agree after
//!   every outcome, and a failed or cancelled mint leaves both untouched.
//!
//! # What runs for real
//!
//! The real `ah` binary, the real registry and credential files under a
//! temporary `AH_HOME`, and the library's own classifier
//! (`CredentialKind::classify_deep`) to read the payload back.
//!
//! # Mocks
//!
//! Exactly one: a fake `claude` shell script on `PATH`. The real `claude
//! setup-token` and the real Claude Code login need a browser and a live
//! account, which a hermetic test cannot have. The script prints a consent
//! URL and an invented `sk-ant-oat01-` token (or fails, is cancelled, or
//! prints nothing token-shaped), writes an invented OAuth login file when run
//! as a login, and appends one line per invocation to a log so a test can
//! assert which verb ran. Every token is an invented marker that the tests
//! assert never reaches stdout or stderr.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use ah_credentials::storage::{
    load_registry, read_account_credentials, save_registry, write_account_credentials,
};
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CapturedCredential, CredentialKind, CredentialsConfig,
    setup_token_credential_json,
};
use tempfile::{TempDir, tempdir};

/// The token the account holds before a re-mint.
const OLD_TOKEN: &str = "sk-ant-oat01-INVENTED-OLD-SETUP-TOKEN-0001";
/// The token the fake `claude setup-token` mints.
const NEW_TOKEN: &str = "sk-ant-oat01-INVENTED-NEW-SETUP-TOKEN-0002";
/// The refresh token of the fake regular login.
const LOGIN_REFRESH: &str = "invented-login-refresh-token-0003";
const LOGIN_ACCESS: &str = "invented-login-access-token-0004";

/// A fake `claude` and the directory it lives in.
struct Fixture {
    home: TempDir,
    bin_dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let bin_dir = tempdir().expect("bin dir");
        let script = format!(
            r#"#!/bin/sh
echo "$1" >> "$FAKE_CLAUDE_LOG"
case "$1" in
setup-token)
  case "$FAKE_CLAUDE_MODE" in
  mint)
    echo "Open https://example.invalid/consent to approve"
    echo "{NEW_TOKEN}"
    exit 0 ;;
  fail)
    echo "the provider refused" >&2
    exit 1 ;;
  cancel)
    echo "Open https://example.invalid/consent to approve"
    exit 130 ;;
  garbage)
    echo "done, but there is nothing token-shaped here"
    exit 0 ;;
  esac ;;
*)
  case "$FAKE_CLAUDE_LOGIN" in
  ok)
    mkdir -p "$HOME/.claude"
    printf '{{"claudeAiOauth":{{"accessToken":"{LOGIN_ACCESS}","refreshToken":"{LOGIN_REFRESH}","expiresAt":4102444800000,"scopes":["user:inference","user:profile"]}}}}' > "$HOME/.claude/.credentials.json"
    exit 0 ;;
  *)
    exit 1 ;;
  esac ;;
esac
"#
        );
        let path = bin_dir.path().join("claude");
        std::fs::write(&path, script).expect("write fake claude");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Self {
            home: tempdir().expect("home"),
            bin_dir,
        }
    }

    fn creds(&self) -> PathBuf {
        self.home.path().join("credentials")
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.creds()),
            ..CredentialsConfig::default()
        }
    }

    fn log(&self) -> PathBuf {
        self.home.path().join("fake-claude.log")
    }

    /// The verbs the fake `claude` was invoked with (`setup-token`, or an
    /// empty line for a login).
    fn invocations(&self) -> Vec<String> {
        std::fs::read_to_string(self.log())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Run `ah <args>` with the fake `claude` first on `PATH`. `mode` says
    /// what `claude setup-token` does; `login` whether a regular login works.
    fn ah(&self, mode: &str, login: &str, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.bin_dir.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(assert_cmd::cargo::cargo_bin("ah"))
            .args(args)
            .env("AH_HOME", self.home.path())
            .env("HOME", self.home.path())
            .env("PATH", path)
            .env("FAKE_CLAUDE_LOG", self.log())
            .env("FAKE_CLAUDE_MODE", mode)
            .env("FAKE_CLAUDE_LOGIN", login)
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.home.path().join("browser-profiles"),
            )
            .env_remove("AH_CLAUDE_BINARY")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_VAULT_PASSPHRASE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("run ah")
    }

    /// Store a Claude account holding `payload`, labelled `kind`.
    async fn seed(&self, name: &str, kind: Option<CredentialKind>, payload: &serde_json::Value) {
        let config = self.config();
        let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
        account.credential_kind = kind;
        account.status = AccountStatus::Error;
        write_account_credentials(&config, &account, payload, None, None)
            .await
            .expect("write credentials");
        let mut registry = load_registry(&config).await.expect("registry");
        registry.accounts.push(account);
        save_registry(&config, &registry).await.expect("save registry");
    }

    async fn seed_setup_token(&self, name: &str) {
        let payload = setup_token_credential_json(&CapturedCredential {
            provider: "claude".into(),
            access_token: OLD_TOKEN.into(),
            expires_at: Some("2030-01-01T00:00:00Z".into()),
            mint_count: None,
        });
        self.seed(name, Some(CredentialKind::LongLivedIssuedToken), &payload).await;
    }

    /// Every file under the credentials directory, by path, with its bytes.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut stack = vec![self.creds()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    found.insert(path.clone(), std::fs::read(&path).expect("read"));
                }
            }
        }
        found
    }

    /// The registry kind and the kind the stored payload classifies as; the
    /// two must agree after every outcome.
    async fn kinds(&self, name: &str) -> (Option<CredentialKind>, CredentialKind) {
        let config = self.config();
        let registry = load_registry(&config).await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent(name, &AgentSoftware::Claude)
            .cloned()
            .expect("the account is registered");
        let payload =
            read_account_credentials(&config, &account, None).await.expect("read payload");
        (
            account.credential_kind,
            CredentialKind::classify_deep(&AgentSoftware::Claude, &payload),
        )
    }

    async fn assert_kinds_agree(&self, name: &str) -> CredentialKind {
        let (registry, payload) = self.kinds(name).await;
        assert_eq!(
            registry,
            Some(payload),
            "the registry kind and the payload classification must agree"
        );
        payload
    }

    async fn stored_token(&self, name: &str) -> String {
        let config = self.config();
        let registry = load_registry(&config).await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent(name, &AgentSoftware::Claude)
            .cloned()
            .expect("account");
        let payload = read_account_credentials(&config, &account, None).await.expect("payload");
        payload["CLAUDE_CODE_OAUTH_TOKEN"].as_str().unwrap_or_default().to_string()
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_no_secret(shown: &str) {
    for secret in [OLD_TOKEN, NEW_TOKEN, LOGIN_REFRESH, LOGIN_ACCESS] {
        assert!(
            !shown.contains(secret),
            "a credential reached the output: {shown}"
        );
    }
}

// ---- ah credentials reauth -------------------------------------------------

/// Regression (gap 2): reauth of a setup-token account re-mints a setup token.
/// Before the fix it ran the regular Claude login and wrote that over the
/// token.
#[tokio::test]
async fn reauth_of_a_setup_token_account_remints_a_setup_token_and_keeps_the_kind() {
    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;

    let out = fixture.ah("mint", "ok", &["credentials", "reauth", "work"]);
    let shown = text(&out);
    assert!(out.status.success(), "reauth failed: {shown}");
    assert_no_secret(&shown);

    assert_eq!(
        fixture.invocations(),
        vec!["setup-token".to_string()],
        "only the setup-token mint ran, never the regular login"
    );
    assert_eq!(fixture.stored_token("work").await, NEW_TOKEN);
    assert_eq!(
        fixture.assert_kinds_agree("work").await,
        CredentialKind::LongLivedIssuedToken
    );
}

/// Acceptance 7: a failed, cancelled or token-less mint changes nothing, and
/// each says so with its own message. Missing `claude` is the fourth case.
#[tokio::test]
async fn a_failed_or_cancelled_remint_leaves_the_credential_and_registry_untouched() {
    let cases = [
        ("fail", "exited with", "`claude setup-token` exited with"),
        ("cancel", "cancelled", "was cancelled"),
        (
            "garbage",
            "no token",
            "no Claude setup token was provided or captured",
        ),
    ];
    let mut messages = Vec::new();
    for (mode, label, expected) in cases {
        let fixture = Fixture::new();
        fixture.seed_setup_token("work").await;
        let before = fixture.snapshot();

        let out = fixture.ah(mode, "ok", &["credentials", "reauth", "work"]);
        let shown = text(&out);
        assert!(!out.status.success(), "{label}: reauth must fail: {shown}");
        assert!(shown.contains(expected), "{label}: {shown}");
        assert_no_secret(&shown);
        assert_eq!(fixture.snapshot(), before, "{label}: files changed");
        assert_eq!(
            fixture.assert_kinds_agree("work").await,
            CredentialKind::LongLivedIssuedToken
        );
        assert!(
            !fixture.invocations().iter().any(|verb| verb != "setup-token"),
            "{label}: the regular login must not run"
        );
        messages.push(expected);
    }
    messages.sort_unstable();
    messages.dedup();
    assert_eq!(messages.len(), 3, "each failure has its own message");

    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;
    let before = fixture.snapshot();
    let out = fixture.ah(
        "mint",
        "ok",
        &[
            "credentials",
            "reauth",
            "work",
            "--claude-bin",
            "/nonexistent/claude",
        ],
    );
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(shown.contains("failed to launch"), "{shown}");
    assert_eq!(fixture.snapshot(), before);
}

/// Acceptance 1: a kind change is never silent. `--method web` would sign in
/// with a regular login, so without the flag it is refused before anything is
/// driven, and the refusal names the kind and the remedy.
#[tokio::test]
async fn reauth_never_changes_a_setup_token_to_a_regular_login_without_the_flag() {
    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;
    let before = fixture.snapshot();

    let out = fixture.ah(
        "mint",
        "ok",
        &["credentials", "reauth", "work", "--method", "web"],
    );
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(
        shown.contains("long-lived-issued-token"),
        "names the kind: {shown}"
    );
    assert!(
        shown.contains("--allow-kind-change"),
        "names the flag: {shown}"
    );
    assert!(
        shown.contains("setup token"),
        "says how to re-mint: {shown}"
    );
    assert!(fixture.invocations().is_empty(), "nothing was driven");
    assert_eq!(fixture.snapshot(), before);
}

/// Acceptance 1: with the flag, the warning comes first on stderr, the regular
/// login replaces the token, and the registry and payload record the same
/// (executor-scoped) kind.
#[tokio::test]
async fn the_flag_warns_then_replaces_the_setup_token_and_records_the_new_kind_consistently() {
    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;

    let out = fixture.ah(
        "mint",
        "ok",
        &["credentials", "reauth", "work", "--allow-kind-change"],
    );
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning") && stderr.contains("rotating-token"),
        "the kind change is warned about on stderr: {stderr}"
    );
    assert_no_secret(&shown);
    assert_eq!(
        fixture.invocations(),
        vec![String::new()],
        "the regular login ran"
    );
    assert_eq!(
        fixture.assert_kinds_agree("work").await,
        CredentialKind::RotatingToken
    );
}

/// Acceptance 1 and 7 with the flag: a failed regular login leaves the setup
/// token and its registry entry as they were.
#[tokio::test]
async fn a_failed_login_after_the_flag_leaves_the_setup_token_untouched() {
    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;
    let before = fixture.snapshot();

    let out = fixture.ah(
        "mint",
        "fail",
        &["credentials", "reauth", "work", "--allow-kind-change"],
    );
    assert!(!out.status.success(), "{}", text(&out));
    assert_eq!(fixture.snapshot(), before);
    assert_eq!(
        fixture.assert_kinds_agree("work").await,
        CredentialKind::LongLivedIssuedToken
    );
}

/// A regular Claude login (a rotating token) still re-authenticates through
/// the regular login, and its registry entry records the payload's kind.
#[tokio::test]
async fn reauth_of_a_regular_login_account_still_runs_the_login() {
    let fixture = Fixture::new();
    let stale = serde_json::json!({"claudeAiOauth": {
        "accessToken": "invented-stale-access", "refreshToken": "invented-stale-refresh",
        "expiresAt": 1
    }});
    fixture.seed("login", Some(CredentialKind::RotatingToken), &stale).await;

    let out = fixture.ah("mint", "ok", &["credentials", "reauth", "login"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_eq!(fixture.invocations(), vec![String::new()]);
    assert_eq!(
        fixture.assert_kinds_agree("login").await,
        CredentialKind::RotatingToken
    );
}

// ---- ah accounts add --method setup-token ----------------------------------

/// Acceptance 3 and 6: the setup-token method mints through the fake
/// `claude setup-token`, stores a shared `LongLivedIssuedToken` under the
/// label, prints no token, and `--json` reports the kind.
#[tokio::test]
async fn accounts_add_mints_and_stores_a_setup_token() {
    let fixture = Fixture::new();

    let out = fixture.ah(
        "mint",
        "ok",
        &[
            "accounts",
            "add",
            "claude",
            "--method",
            "setup-token",
            "--label",
            "work",
            "--json",
        ],
    );
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secret(&shown);
    assert!(!shown.contains("do not drive yet"), "{shown}");
    assert_eq!(fixture.invocations(), vec!["setup-token".to_string()]);

    // `--json` prints one object and nothing else on stdout: the teed provider
    // output and the mint summary go to stderr.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let view: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is exactly one json object");
    assert_eq!(view["credentialKind"], "long-lived-issued-token", "{view}");
    assert_eq!(view["accountId"], "claude:work", "{view}");
    assert_eq!(view["label"], "work", "{view}");

    assert_eq!(fixture.stored_token("work").await, NEW_TOKEN);
    assert_eq!(
        fixture.assert_kinds_agree("work").await,
        CredentialKind::LongLivedIssuedToken
    );
}

/// Acceptance 3 (idempotent / `--replace`-aware): an occupied label is refused
/// before a token is spent, and `--replace` re-mints into it.
#[tokio::test]
async fn accounts_add_refuses_an_occupied_label_unless_replace_is_given() {
    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;
    let before = fixture.snapshot();

    let args = [
        "accounts",
        "add",
        "claude",
        "--method",
        "setup-token",
        "--label",
        "work",
    ];
    let out = fixture.ah("mint", "ok", &args);
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(shown.contains("--replace"), "{shown}");
    assert!(fixture.invocations().is_empty(), "no token was minted");
    assert_eq!(fixture.snapshot(), before);

    let mut replace = args.to_vec();
    replace.push("--replace");
    let out = fixture.ah("mint", "ok", &replace);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(fixture.stored_token("work").await, NEW_TOKEN);
    assert_eq!(
        fixture.assert_kinds_agree("work").await,
        CredentialKind::LongLivedIssuedToken
    );
}

/// Acceptance 5 and 7: a failed or cancelled mint stores no account, each
/// with its own message.
#[tokio::test]
async fn a_failed_or_cancelled_mint_stores_no_account() {
    for (mode, expected) in [
        ("fail", "`claude setup-token` exited with"),
        ("cancel", "was cancelled"),
        ("garbage", "no Claude setup token was provided or captured"),
    ] {
        let fixture = Fixture::new();
        let out = fixture.ah(
            mode,
            "ok",
            &[
                "accounts",
                "add",
                "claude",
                "--method",
                "setup-token",
                "--label",
                "work",
            ],
        );
        let shown = text(&out);
        assert!(!out.status.success(), "{mode}: {shown}");
        assert!(shown.contains(expected), "{mode}: {shown}");
        assert_no_secret(&shown);
        let registry = load_registry(&fixture.config()).await.expect("registry");
        assert!(
            registry.accounts.is_empty(),
            "{mode}: an account was stored"
        );
    }
}

/// Acceptance 9: the "do not drive yet" refusal is gone for the setup-token
/// method and stays for the login-shaped methods that are still not driven.
#[tokio::test]
async fn the_do_not_drive_yet_refusal_stays_for_cli_login_and_browser_session() {
    let fixture = Fixture::new();
    for args in [
        vec!["accounts", "add", "chatgpt"],
        vec!["accounts", "add", "claude", "--method", "browser-session"],
    ] {
        let out = fixture.ah("mint", "ok", &args);
        let shown = text(&out);
        assert!(!out.status.success(), "{args:?}: {shown}");
        assert!(shown.contains("do not drive yet"), "{args:?}: {shown}");
    }
    assert!(fixture.invocations().is_empty());
}

/// `--json` keeps stdout machine-readable for a re-mint too: one object, no
/// token, the kind reported.
#[tokio::test]
async fn reauth_json_prints_one_object_without_the_token() {
    let fixture = Fixture::new();
    fixture.seed_setup_token("work").await;

    let out = fixture.ah("mint", "ok", &["credentials", "--json", "reauth", "work"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert_no_secret(&shown);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let view: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is exactly one json object");
    assert_eq!(view["account"], "work", "{view}");
    assert_eq!(view["credential_kind"], "long-lived-issued-token", "{view}");
    assert_eq!(fixture.stored_token("work").await, NEW_TOKEN);
}
