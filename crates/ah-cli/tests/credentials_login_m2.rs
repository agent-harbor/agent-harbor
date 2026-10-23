// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for `ah credentials login` (Credential-Automation M2):
//! the provider login adapters run by the real `ah` binary in a real Chromium
//! against the vendor fixtures. Specs: `specs/Credential-Automation.md` §
//! "Product Path: `ah credentials login`", `specs/CLI/credentials.md`.
//!
//! # What runs for real
//!
//! The real `ah` binary, a REAL Chromium (the Nix dev shell's `chromium`, or
//! `AH_TEST_CHROMIUM` / `PLAYWRIGHT_CHROMIUM_EXECUTABLE`) started headless on a
//! real user-data directory and driven over a real DevTools WebSocket, the real
//! adapters, the real vault storage and decryption, and the fixture vendors of
//! `ah-cred-test-server` served in-process on loopback. A missing browser fails
//! the test with a message; nothing is skipped.
//!
//! # Mocks and stand-ins, and why each is needed
//!
//! * The vendors are the hermetic fixtures: a live provider needs a real
//!   subscription and must never be contacted from CI. They are strict relying
//!   parties (PKCE, single-use codes, anti-forgery tokens, sudo mode, TOTP).
//! * `OperatorInTheSameBrowser` stands in for the human who signs in to Google
//!   in the visible window. A person cannot be driven by a test, so the test
//!   attaches to the SAME browser (its DevTools port, from `DevToolsActivePort`
//!   in the profile) and fills in the fixture's sign-in form itself, after the
//!   command has printed its prompt, and then presses Enter on the command's
//!   standard input. That is exactly the operator's part of the protocol; the
//!   `ah` side contains no test hook.
//! * `RewritingProxy` sits between the browser and a fixture and rewrites a
//!   response body in flight. It stands in for a vendor whose page differs from
//!   the one the adapter expects, which a real vendor does not offer on demand;
//!   it is how the tests prove the captured value is read from the page.
//! * `--no-sandbox` and friends (`AH_MINT_BROWSER_ARGS`): the Nix/CI sandbox
//!   cannot run Chromium's own sandbox.
//!
//! Every identity and token is invented. The tests decrypt the stored objects
//! themselves and assert that none of their secret values (nor the password or
//! passphrase) appears in the command's stdout or stderr.
//!
//! # Platform
//!
//! Linux only, like the other real-browser tests: the Nix dev shell provisions a
//! launchable Chromium there and deliberately not on macOS.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ah_cred_test_server::vendor::{
    FIXTURE_EMAIL, FIXTURE_PASSWORD, VendorConfig, VendorReport, oauth_client_id,
};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::{CredentialsConfig, decrypt_credential_data};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::Message;

const PASSPHRASE: &str = "fleet-vault-passphrase";
const EXECUTOR: &str = "ws-test";
/// RFC 6238 Appendix B seed (Base32).
const TOTP_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn chromium() -> PathBuf {
    for var in ["AH_TEST_CHROMIUM", "PLAYWRIGHT_CHROMIUM_EXECUTABLE"] {
        if let Some(path) = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_file()) {
            return path;
        }
    }
    which::which("chromium").unwrap_or_else(|_| {
        panic!(
            "no Chromium found: run inside the Nix dev shell, or set AH_TEST_CHROMIUM to a \
             Chromium executable (this test asserts the real-browser path and does not skip)"
        )
    })
}

const BROWSER_ARGS: &str = "--no-sandbox --disable-gpu --disable-dev-shm-usage --no-zygote";

struct Fixture {
    base: String,
    http: reqwest::Client,
    _server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        Self::start_with(ServerConfig::default()).await
    }

    async fn start_with(config: ServerConfig) -> Self {
        let (local, handle) = serve(SocketAddr::from(([127, 0, 0, 1], 0)), AppState::new(config))
            .await
            .expect("spawn the vendor fixtures");
        Self {
            base: format!("http://127.0.0.1:{}", local.port()),
            http: reqwest::Client::new(),
            _server: handle,
        }
    }

    async fn configure(&self, config: VendorConfig) {
        let response = self
            .http
            .post(format!("{}/api/vendor/config", self.base))
            .json(&config)
            .send()
            .await
            .expect("vendor config");
        assert!(response.status().is_success());
    }

    async fn enroll_totp(&self, seed: &str) {
        let response = self
            .http
            .post(format!("{}/api/totp-secret", self.base))
            .json(&json!({ "secret_base32": seed }))
            .send()
            .await
            .expect("totp secret");
        assert!(response.status().is_success());
    }

    async fn report(&self) -> VendorReport {
        self.http
            .get(format!("{}/api/vendor/report", self.base))
            .send()
            .await
            .expect("report")
            .json()
            .await
            .expect("report json")
    }

    /// The status the vendor answers a bearer-token request with.
    async fn bearer_status(&self, path: &str, token: &str) -> u16 {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(token)
            .send()
            .await
            .expect("bearer request")
            .status()
            .as_u16()
    }
}

fn count(map: &BTreeMap<String, u64>, provider: &str) -> u64 {
    map.get(provider).copied().unwrap_or(0)
}

struct Env {
    decoy: TempDir,
    ah_home: TempDir,
    profiles: TempDir,
}

/// What a finished command left behind.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", self.stdout))
    }
}

impl Env {
    fn new() -> Self {
        Self {
            decoy: TempDir::new().unwrap(),
            ah_home: TempDir::new().unwrap(),
            profiles: TempDir::new().unwrap(),
        }
    }

    fn creds_dir(&self) -> PathBuf {
        self.ah_home.path().join("credentials")
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.creds_dir()),
            ..Default::default()
        }
    }

    /// The `ah` binary on decoy HOME/AH_HOME/profiles so nothing real is
    /// touched. stdin is null: a login that still waited for a person would read
    /// EOF and stop, which is exactly what these tests must catch.
    fn ah(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.env("HOME", self.decoy.path())
            .env("XDG_CONFIG_HOME", self.decoy.path().join(".config"))
            .env("XDG_DATA_HOME", self.decoy.path().join(".local/share"))
            .env("AH_HOME", self.ah_home.path())
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles.path())
            .env("AH_MINT_BROWSER_ARGS", BROWSER_ARGS)
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("AH_LOGIN_PASSWORD", FIXTURE_PASSWORD)
            .env_remove("AH_PERSONAL_BROWSER_HOME")
            .stdin(Stdio::null());
        cmd
    }

    /// `ah credentials --json login --provider <p> …` against `base`, headless.
    fn login(&self, base: &str, provider: &str, account: &str, extra: &[&str]) -> Command {
        self.login_as(FIXTURE_EMAIL, base, provider, account, extra)
    }

    fn login_as(
        &self,
        email: &str,
        base: &str,
        provider: &str,
        account: &str,
        extra: &[&str],
    ) -> Command {
        let mut cmd = self.ah();
        cmd.args([
            "credentials",
            "--json",
            "login",
            "--provider",
            provider,
            "--account",
            account,
            "--email",
            email,
            "--vendor-base",
            base,
            "--headless",
            "--executor",
            EXECUTOR,
        ])
        .arg("--browser-bin")
        .arg(chromium())
        .args(extra);
        cmd
    }
}

async fn run(mut cmd: Command) -> Run {
    tokio::task::spawn_blocking(move || {
        let output = cmd.output().expect("run ah");
        Run {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    })
    .await
    .unwrap()
}

/// A free loopback port for a redirect listener (bound, then released).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn redirect_uri_arg(port: u16) -> String {
    format!("http://127.0.0.1:{port}/auth/callback")
}

/// The sealed object a result names, decrypted with the fleet passphrase.
fn open_object(path: &str) -> Value {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    decrypt_credential_data(&bytes, PASSPHRASE).expect("the object decrypts with the passphrase")
}

/// The secret string values of a decrypted payload: tokens, keys and cookie
/// values (what must never reach the terminal).
fn secret_values(payload: &Value) -> Vec<String> {
    fn walk(value: &Value, key: &str, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => map.iter().for_each(|(k, v)| walk(v, k, out)),
            Value::Array(items) => items.iter().for_each(|v| walk(v, key, out)),
            Value::String(s) if s.len() >= 8 => {
                let secret_key = matches!(
                    key,
                    "access_token"
                        | "refresh_token"
                        | "id_token"
                        | "key"
                        | "accessToken"
                        | "refreshToken"
                        | "COPILOT_GITHUB_TOKEN"
                        | "CURSOR_API_KEY"
                        | "value"
                );
                if secret_key {
                    out.push(s.clone());
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(payload, "", &mut out);
    out
}

/// Assert the invariants every successful login shares and return the result
/// document and the decrypted payload of each stored object (by agent+kind).
fn check_success(
    run: &Run,
    provider: &str,
    account: &str,
    expected: &[(&str, &str, &str)],
) -> (Value, Vec<Value>) {
    assert_eq!(run.code, 0, "login failed: {}", run.all());
    let doc = run.json();
    assert_eq!(doc["schema"], "ah-credentials-login/v1");
    assert_eq!(doc["status"], "ok");
    assert_eq!(doc["provider"], provider);
    assert_eq!(doc["account"], account);
    assert_eq!(doc["registryAccount"], false);
    let stored = doc["stored"].as_array().expect("stored array");
    let shape: Vec<(String, String, String)> = stored
        .iter()
        .map(|s| {
            (
                s["agent"].as_str().unwrap().to_string(),
                s["kind"].as_str().unwrap().to_string(),
                s["scope"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected: Vec<(String, String, String)> = expected
        .iter()
        .map(|(a, k, s)| (a.to_string(), k.to_string(), s.to_string()))
        .collect();
    assert_eq!(shape, expected, "stored objects");

    let mut payloads = Vec::new();
    let mut secrets = vec![FIXTURE_PASSWORD.to_string(), PASSPHRASE.to_string()];
    for object in stored {
        let path = object["path"].as_str().unwrap();
        assert!(
            path.contains(&format!("/keys/{account}/")),
            "stored under the account's keys: {path}"
        );
        if object["scope"] == "executor" {
            assert!(path.contains(&format!("/executors/{EXECUTOR}/")), "{path}");
        } else {
            assert!(!path.contains("/executors/"), "{path}");
        }
        let raw = std::fs::read(path).unwrap();
        let payload = open_object(path);
        let values = secret_values(&payload);
        assert!(
            !values.is_empty(),
            "the payload holds a secret to look for: {path}"
        );
        for value in &values {
            let needle = value.as_bytes();
            assert!(
                !raw.windows(needle.len()).any(|w| w == needle),
                "{path} is not stored in cleartext"
            );
        }
        secrets.extend(values);
        payloads.push(payload);
    }
    let output = run.all();
    for secret in &secrets {
        assert!(
            !output.contains(secret.as_str()),
            "a secret reached the terminal output"
        );
    }
    (doc, payloads)
}

// ---------------------------------------------------------------------------
// Credential-typing providers
// ---------------------------------------------------------------------------

/// Codex: the identifier and password steps are TYPED into the page, consent is
/// approved for the expected client, the redirect lands on the command's own
/// loopback listener, and the PKCE exchange yields a rotating login stored per
/// executor, encrypted, with nothing secret on the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_codex_types_the_sign_in_and_seals_a_per_executor_rotating_token() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let redirect = redirect_uri_arg(free_port());
    let run = run(env.login(
        &fixture.base,
        "codex",
        "work",
        &[
            "--client-id",
            oauth_client_id("openai").unwrap(),
            "--redirect-uri",
            &redirect,
        ],
    ))
    .await;
    let (doc, payloads) = check_success(
        &run,
        "codex",
        "work",
        &[("codex", "rotating-token", "executor")],
    );
    assert_eq!(doc["typedFields"], json!(["email", "password"]));
    assert_eq!(
        doc["browser"],
        json!({ "headless": true, "profile": "temporary" })
    );
    assert_eq!(doc["challengesAnswered"], 0);
    assert_eq!(doc["operatorEscalations"], 0);
    let auth = &payloads[0];
    assert!(auth["tokens"]["access_token"].as_str().is_some_and(|t| !t.is_empty()));
    assert!(auth["tokens"]["refresh_token"].as_str().is_some_and(|t| !t.is_empty()));

    let report = fixture.report().await;
    assert_eq!(count(&report.consents_approved, "openai"), 1);
    assert_eq!(count(&report.credentials_issued, "openai"), 1);
    assert_eq!(report.flagged_blocks, 0);
    // The registry was not touched: the login is a vault object only.
    assert!(!env.creds_dir().join("accounts.toml").exists());
}

/// Grok: discovery over the browser, the combined credentials form, consent and
/// the exchange; stored per executor under the `<issuer>::<client-id>` key. The
/// password comes from a file (the other accepted source).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_grok_reads_discovery_and_seals_the_oidc_entry() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let password_file = env.decoy.path().join("pw");
    std::fs::write(&password_file, format!("{FIXTURE_PASSWORD}\n")).unwrap();
    let mut cmd = env.login(
        &fixture.base,
        "grok",
        "work",
        &[
            "--client-id",
            oauth_client_id("xai").unwrap(),
            "--password-file",
        ],
    );
    cmd.arg(&password_file).env_remove("AH_LOGIN_PASSWORD");
    let run = run(cmd).await;
    let (doc, payloads) = check_success(
        &run,
        "grok",
        "work",
        &[("grok", "rotating-token", "executor")],
    );
    assert_eq!(doc["typedFields"], json!(["email", "password"]));
    let entry_key = format!("{}/vendor/xai::fixture-grok-cli-client", fixture.base);
    assert!(
        payloads[0].get(&entry_key).is_some(),
        "keyed by issuer and client: {payloads:?}"
    );
    assert_eq!(count(&fixture.report().await.credentials_issued, "xai"), 1);
}

/// Copilot: credentials, sudo re-entry and the token form are typed; the token
/// holds only Copilot Requests, the vendor accepts it, and the command says it is
/// held as a vault object only (the registry cannot hold Copilot accounts).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_copilot_mints_a_vault_object_only_token_and_says_so() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let run = run(env.login(
        &fixture.base,
        "copilot",
        "work",
        &["--token-name", "ws-copilot", "--token-days", "30"],
    ))
    .await;
    let (doc, payloads) = check_success(
        &run,
        "copilot",
        "work",
        &[("copilot", "long-lived-issued-token", "shared")],
    );
    let token = payloads[0]["COPILOT_GITHUB_TOKEN"].as_str().unwrap();
    assert_eq!(payloads[0]["permissions"], json!(["copilot_requests"]));
    assert_eq!(
        fixture.bearer_status("/vendor/github/api/copilot", token).await,
        200
    );
    assert_eq!(
        fixture.bearer_status("/vendor/github/api/copilot", &format!("{token}x")).await,
        401,
        "the vendor only accepts the token it issued"
    );
    assert!(doc["stored"][0]["expiresAt"].is_string());
    assert!(
        run.stderr.contains("vault objects only") && run.stderr.contains("registry"),
        "the command says Copilot is vault-object-only: {}",
        run.stderr
    );
    // The registry does not hold it and no account was created for it.
    assert!(!env.creds_dir().join("accounts.toml").exists());
    // Password typed at the credentials form, again at sudo, and the token form.
    let typed = doc["typedFields"].as_array().unwrap();
    for field in ["email", "password", "name", "expiration_days"] {
        assert!(
            typed.iter().any(|t| t == field),
            "{field} was typed: {typed:?}"
        );
    }
}

/// Cursor, both flows: the dashboard API key is shared and accepted by the
/// vendor; the native login is a rotating token stored per executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_cursor_api_key_is_shared_and_native_login_is_per_executor() {
    let fixture = Fixture::start().await;
    let env = Env::new();

    let key_run =
        run(env.login(&fixture.base, "cursor", "work", &["--token-name", "ws-key"])).await;
    let (_, payloads) = check_success(
        &key_run,
        "cursor",
        "work",
        &[("cursor-cli", "long-lived-issued-token", "shared")],
    );
    let key = payloads[0]["CURSOR_API_KEY"].as_str().unwrap();
    assert_eq!(
        fixture.bearer_status("/vendor/cursor/api/whoami", key).await,
        200
    );

    let native_run = run(env.login(
        &fixture.base,
        "cursor",
        "native",
        &["--cursor-flow", "native"],
    ))
    .await;
    let (_, payloads) = check_success(
        &native_run,
        "cursor",
        "native",
        &[("cursor-cli", "rotating-token", "executor")],
    );
    assert!(payloads[0]["accessToken"].as_str().is_some_and(|t| !t.is_empty()));
    assert_eq!(
        count(&fixture.report().await.credentials_issued, "cursor"),
        2
    );
}

/// The browser is launched with the login posture: a vendor that refuses
/// automated browsers (webdriver, `HeadlessChrome`) does not flag the command.
/// The control (a browser without the posture IS flagged) is the library test
/// `cdp_transport_posture_is_what_keeps_the_vendor_from_flagging_the_browser`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_is_not_flagged_by_a_vendor_that_refuses_automated_browsers() {
    let fixture = Fixture::start().await;
    fixture
        .configure(VendorConfig {
            flag_automation: true,
            ..VendorConfig::default()
        })
        .await;
    let env = Env::new();
    let run = run(env.login(&fixture.base, "cursor", "work", &[])).await;
    check_success(
        &run,
        "cursor",
        "work",
        &[("cursor-cli", "long-lived-issued-token", "shared")],
    );
    assert_eq!(fixture.report().await.flagged_blocks, 0);
}

/// A managed Agent Browser Profile is used and locked for the run, and released
/// afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_runs_in_a_managed_browser_profile_and_releases_it() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let profile = env.profiles.path().join("ws-profile");
    std::fs::create_dir_all(profile.join("browsers/chromium")).unwrap();
    agent_browser_profiles::ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: "ws-profile".to_string(),
        ..agent_browser_profiles::ProfileMetadata::default()
    }
    .write_to(profile.join("metadata.json"))
    .unwrap();
    let run1 = run(env.login(
        &fixture.base,
        "cursor",
        "work",
        &["--browser-profile", "ws-profile"],
    ))
    .await;
    assert_eq!(run1.code, 0, "{}", run1.all());
    assert_eq!(run1.json()["browser"]["profile"], "managed");
    // Released: a second run in the same profile is not refused as in use.
    let run2 = run(env.login(
        &fixture.base,
        "cursor",
        "second",
        &["--browser-profile", "ws-profile"],
    ))
    .await;
    assert_eq!(run2.code, 0, "{}", run2.all());
    assert!(
        !profile.join(".ah-browser.lock").exists(),
        "the profile lock is released after the login"
    );
}

// ---------------------------------------------------------------------------
// Fail closed
// ---------------------------------------------------------------------------

/// A password the vendor rejects is exit 1 and stores nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_with_a_rejected_password_stores_nothing() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let mut cmd = env.login(&fixture.base, "cursor", "work", &[]);
    cmd.env("AH_LOGIN_PASSWORD", "not the password");
    let run = run(cmd).await;
    assert_eq!(run.code, 1, "{}", run.all());
    let doc = run.json();
    assert_eq!(doc["status"], "failed");
    assert_eq!(doc["reason"], "login-failed");
    assert!(!env.creds_dir().join("keys").exists());
    assert_eq!(
        count(&fixture.report().await.credentials_issued, "cursor"),
        0
    );
    assert!(!run.all().contains("not the password"));
}

/// The second-factor page goes to the challenge hook. With no factor enrolled
/// in the vault the hook refuses: exit 4, nothing issued, nothing stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_second_factor_without_an_enrolled_factor_fails_closed() {
    let fixture = Fixture::start_with(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    fixture.enroll_totp(TOTP_SEED).await;
    let env = Env::new();
    let redirect = redirect_uri_arg(free_port());
    let run = run(env.login(
        &fixture.base,
        "codex",
        "work",
        &[
            "--client-id",
            oauth_client_id("openai").unwrap(),
            "--redirect-uri",
            &redirect,
        ],
    ))
    .await;
    assert_eq!(run.code, 4, "{}", run.all());
    let doc = run.json();
    assert_eq!(doc["reason"], "second-factor-refused");
    assert_eq!(doc["exitCode"], 4);
    assert!(!env.creds_dir().join("keys").exists(), "nothing was stored");
    let report = fixture.report().await;
    assert_eq!(count(&report.credentials_issued, "openai"), 0);
    assert_eq!(count(&report.consents_approved, "openai"), 0);
}

/// With a TOTP factor enrolled in the vault for the account, the real
/// authenticator hook solves the page unattended (no human), exactly once; a
/// seed that is not the enrolled one yields a code the vendor refuses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_second_factor_is_solved_from_the_vault_seed_and_a_wrong_seed_is_not() {
    let fixture = Fixture::start_with(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    fixture.enroll_totp(TOTP_SEED).await;

    let env = Env::new();
    ah_credentials::two_factor::VaultTwoFactorStore::new(env.config(), PASSPHRASE)
        .enroll_totp("work", "totp-1", TOTP_SEED)
        .await
        .unwrap();
    let run1 = run(env.login(&fixture.base, "cursor", "work", &[])).await;
    let (doc, _) = check_success(
        &run1,
        "cursor",
        "work",
        &[("cursor-cli", "long-lived-issued-token", "shared")],
    );
    assert_eq!(doc["challengesAnswered"], 1);
    assert_eq!(doc["operatorEscalations"], 0);
    assert!(
        doc["typedFields"].as_array().unwrap().iter().any(|f| f == "code"),
        "the one-time code was typed: {doc}"
    );
    assert!(!run1.all().contains(TOTP_SEED));

    let wrong = Env::new();
    ah_credentials::two_factor::VaultTwoFactorStore::new(wrong.config(), PASSPHRASE)
        .enroll_totp("work", "totp-1", "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP")
        .await
        .unwrap();
    let issued_before = count(&fixture.report().await.credentials_issued, "cursor");
    let run2 = run(wrong.login(&fixture.base, "cursor", "work", &[])).await;
    assert_eq!(run2.code, 1, "{}", run2.all());
    assert!(!wrong.creds_dir().join("keys/work/cursor-cli.enc").exists());
    assert_eq!(
        count(&fixture.report().await.credentials_issued, "cursor"),
        issued_before
    );
}

/// Arguments are checked before any browser starts: nothing here launches one
/// (the browser binary is a path that does not exist, and the run still ends
/// with the argument's own message).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_refuses_unsafe_arguments_before_starting_a_browser() {
    let env = Env::new();
    let missing_browser = "/nonexistent/chromium";
    let try_args = |extra: &[&str], vendor: &str, provider: &str| {
        let mut cmd = env.ah();
        cmd.args([
            "credentials",
            "--json",
            "login",
            "--provider",
            provider,
            "--email",
            FIXTURE_EMAIL,
            "--vendor-base",
            vendor,
            "--browser-bin",
            missing_browser,
        ])
        .args(extra);
        cmd
    };
    // Plain http to a non-loopback vendor: credentials would cross the network
    // in clear text.
    let r = run(try_args(
        &["--headless"],
        "http://login.vendor.example",
        "cursor",
    ))
    .await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("must be https"), "{}", r.stderr);
    // Headless is for loopback mocks only.
    let r = run(try_args(
        &["--headless"],
        "https://login.vendor.example",
        "cursor",
    ))
    .await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("loopback"), "{}", r.stderr);
    // Gemini takes no password at all.
    let r = run(try_args(
        &[
            "--password-stdin",
            "--browser-profile",
            "p",
            "--client-id",
            "x",
        ],
        "https://accounts.vendor.example",
        "gemini",
    ))
    .await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("never types a Google credential"),
        "{}",
        r.stderr
    );
    // Gemini needs a persistent profile.
    let r = run(try_args(
        &["--client-id", "x"],
        "https://accounts.vendor.example",
        "gemini",
    ))
    .await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("--browser-profile or --profile-dir"),
        "{}",
        r.stderr
    );
    // The vault passphrase is required.
    let mut cmd = try_args(&[], "https://login.vendor.example", "cursor");
    cmd.env_remove("AH_VAULT_PASSPHRASE");
    let r = run(cmd).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("vault passphrase"), "{}", r.stderr);
    // No password source.
    let mut cmd = try_args(&[], "https://login.vendor.example", "cursor");
    cmd.env_remove("AH_LOGIN_PASSWORD");
    let r = run(cmd).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("AH_LOGIN_PASSWORD"), "{}", r.stderr);
    // grok needs the client it acts for.
    let r = run(try_args(&[], "https://login.vendor.example", "grok")).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("--client-id"), "{}", r.stderr);
    assert!(!env.creds_dir().join("keys").exists());
}

// ---------------------------------------------------------------------------
// Mutation checks: the captured result depends on the page
// ---------------------------------------------------------------------------

/// A reverse proxy to a fixture that rewrites text response bodies.
struct RewritingProxy {
    base: String,
    _server: tokio::task::JoinHandle<()>,
}

impl RewritingProxy {
    async fn start(upstream: &str, rewrites: Vec<(&'static str, &'static str)>) -> Self {
        use axum::Router;
        use axum::body::{Body, Bytes};
        use axum::extract::State;
        use axum::http::{HeaderName, HeaderValue, Request, StatusCode};
        use axum::response::Response;

        #[derive(Clone)]
        struct Proxy {
            upstream: String,
            client: reqwest::Client,
            rewrites: Vec<(&'static str, &'static str)>,
        }

        async fn handle(State(p): State<Proxy>, request: Request<Body>) -> Response {
            let (parts, body) = request.into_parts();
            let bytes: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap_or_default();
            let path = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
            let mut upstream = p
                .client
                .request(
                    reqwest::Method::from_bytes(parts.method.as_str().as_bytes()).unwrap(),
                    format!("{}{path}", p.upstream),
                )
                .header("accept-encoding", "identity")
                .body(bytes.to_vec());
            for (name, value) in &parts.headers {
                if !matches!(name.as_str(), "host" | "content-length" | "accept-encoding") {
                    upstream = upstream.header(name.as_str(), value.as_bytes());
                }
            }
            let response = upstream.send().await.expect("proxy upstream");
            let mut out = Response::builder()
                .status(StatusCode::from_u16(response.status().as_u16()).unwrap());
            let is_text = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|t| t.starts_with("text/html"));
            for (name, value) in response.headers() {
                if matches!(
                    name.as_str(),
                    "content-length" | "transfer-encoding" | "content-encoding"
                ) {
                    continue;
                }
                out = out.header(
                    HeaderName::from_bytes(name.as_str().as_bytes()).unwrap(),
                    HeaderValue::from_bytes(value.as_bytes()).unwrap(),
                );
            }
            let mut body = response.text().await.unwrap_or_default();
            if is_text {
                for (from, to) in &p.rewrites {
                    body = body.replace(from, to);
                }
            }
            out.body(Body::from(body)).unwrap()
        }

        let state = Proxy {
            upstream: upstream.to_string(),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            rewrites,
        };
        let app = Router::new().fallback(handle).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        Self {
            base,
            _server: server,
        }
    }
}

/// The API key stored is the one the PAGE showed: with the page rewritten in
/// flight, the stored key is the rewritten one, which the vendor does not know.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutation_the_captured_api_key_is_read_from_the_page() {
    let fixture = Fixture::start().await;
    let proxy =
        RewritingProxy::start(&fixture.base, vec![("crsr_fixture_", "crsr_tampered_")]).await;
    let env = Env::new();
    let run = run(env.login(&proxy.base, "cursor", "work", &[])).await;
    let (_, payloads) = check_success(
        &run,
        "cursor",
        "work",
        &[("cursor-cli", "long-lived-issued-token", "shared")],
    );
    let key = payloads[0]["CURSOR_API_KEY"].as_str().unwrap();
    assert!(key.starts_with("crsr_tampered_"), "{key}");
    assert_eq!(
        fixture.bearer_status("/vendor/cursor/api/whoami", key).await,
        401
    );

    // Control: straight to the fixture the stored key is the vendor's own.
    let env2 = Env::new();
    let run2 = run_login_again(&env2, &fixture.base).await;
    let (_, payloads2) = check_success(
        &run2,
        "cursor",
        "work",
        &[("cursor-cli", "long-lived-issued-token", "shared")],
    );
    let key2 = payloads2[0]["CURSOR_API_KEY"].as_str().unwrap();
    assert!(key2.starts_with("crsr_fixture_"));
    assert_eq!(
        fixture.bearer_status("/vendor/cursor/api/whoami", key2).await,
        200
    );
}

async fn run_login_again(env: &Env, base: &str) -> Run {
    run(env.login(base, "cursor", "work", &[])).await
}

/// The permission check reads the created token's page: a result page that lists
/// a permission beyond Copilot Requests makes the command refuse to store the
/// token, with the token still issued by the vendor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutation_a_copilot_token_page_listing_other_permissions_is_not_stored() {
    let fixture = Fixture::start().await;
    let proxy = RewritingProxy::start(
        &fixture.base,
        vec![(
            "<li data-testid=\"pat-permission\">copilot_requests</li>",
            "<li data-testid=\"pat-permission\">copilot_requests</li>\
             <li data-testid=\"pat-permission\">contents</li>",
        )],
    )
    .await;
    let env = Env::new();
    let run = run(env.login(&proxy.base, "copilot", "work", &[])).await;
    assert_eq!(run.code, 1, "{}", run.all());
    assert!(
        run.stderr.contains("permissions other than Copilot Requests"),
        "{}",
        run.stderr
    );
    assert!(
        !env.creds_dir().join("keys").exists(),
        "the over-privileged token is not stored"
    );
    assert_eq!(
        count(&fixture.report().await.credentials_issued, "github"),
        1
    );
}

// ---------------------------------------------------------------------------
// Gemini: escalation-first
// ---------------------------------------------------------------------------

fn gemini_args<'a>(profile: &'a str, redirect: &'a str) -> Vec<&'a str> {
    vec![
        "--profile-dir",
        profile,
        "--client-id",
        "fixture-gemini-cli-client",
        "--redirect-uri",
        redirect,
    ]
}

/// With nobody at the terminal the command stops at the Google sign-in: exit 3,
/// the typed reason, nothing stored, and the vendor saw no sign-in at all (no
/// Google credential was typed by Agent Harbor).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_gemini_without_an_operator_stops_and_types_no_google_credential() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let profile = TempDir::new().unwrap();
    let redirect = redirect_uri_arg(free_port());
    let run = run(env.login(
        &fixture.base,
        "gemini",
        "work",
        &gemini_args(profile.path().to_str().unwrap(), &redirect),
    ))
    .await;
    assert_eq!(run.code, 3, "{}", run.all());
    let doc = run.json();
    assert_eq!(
        doc["typedFields"],
        json!([]),
        "Agent Harbor typed into no field before it stopped"
    );
    assert_eq!(doc["reason"], "operator-login-required");
    assert!(
        run.stderr.contains("sign in"),
        "the prompt was shown: {}",
        run.stderr
    );
    assert!(!env.creds_dir().join("keys").exists(), "nothing was stored");
    let report = fixture.report().await;
    assert_eq!(
        count(&report.sign_ins, "google"),
        0,
        "no Google sign-in was typed"
    );
    assert_eq!(count(&report.credentials_issued, "google"), 0);
}

/// The operator-present path. The command prints its prompt and waits; the
/// "operator" (the test) signs in to Google in the SAME browser, outside the
/// command; Enter on the command's standard input resumes it. It then runs the
/// CLI's OAuth flow with chooser and consent only, and seals the CLI login
/// (shared) and the browser session (executor-scoped, the vendor's cookies
/// only, device-bound recorded). No field was typed by Agent Harbor.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn login_gemini_escalates_to_the_operator_who_signs_in_in_the_same_browser() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let profile = TempDir::new().unwrap();
    let redirect = redirect_uri_arg(free_port());
    let mut cmd = env.login(
        &fixture.base,
        "gemini",
        "work",
        &gemini_args(profile.path().to_str().unwrap(), &redirect),
    );
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn ah");

    // Collect stderr line by line so the prompt can be waited for.
    let (lines_tx, lines_rx) = mpsc::channel::<String>();
    let stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut stderr_text = String::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = lines_rx
            .recv_timeout(remaining)
            .unwrap_or_else(|_| panic!("the prompt never appeared; stderr so far: {stderr_text}"));
        stderr_text.push_str(&line);
        stderr_text.push('\n');
        if line.contains("press Enter") {
            break;
        }
    }
    assert!(
        stderr_text.contains("does not type a google credential"),
        "{stderr_text}"
    );

    // The operator signs in, in the browser the command opened.
    OperatorInTheSameBrowser::sign_in(profile.path(), FIXTURE_EMAIL, FIXTURE_PASSWORD).await;
    child.stdin.take().unwrap().write_all(b"\n").unwrap();

    let output = tokio::task::spawn_blocking(move || {
        let mut stdout = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
        let status = child.wait().unwrap();
        reader.join().unwrap();
        (status.code().unwrap_or(-1), stdout)
    })
    .await
    .unwrap();
    for line in lines_rx.try_iter() {
        stderr_text.push_str(&line);
        stderr_text.push('\n');
    }
    let run = Run {
        code: output.0,
        stdout: output.1,
        stderr: stderr_text,
    };
    let (doc, payloads) = check_success(
        &run,
        "gemini",
        "work",
        &[
            ("gemini", "long-lived-issued-token", "shared"),
            ("gemini", "browser-session", "executor"),
        ],
    );
    assert_eq!(doc["operatorEscalations"], 1);
    assert_eq!(
        doc["typedFields"],
        json!([]),
        "Agent Harbor typed into no field"
    );
    assert_eq!(doc["browser"]["profile"], "directory");

    assert!(payloads[0]["refresh_token"].as_str().is_some_and(|t| !t.is_empty()));
    let session = &payloads[1];
    assert_eq!(session["device_bound"], true);
    let cookies = session["cookies"].as_array().unwrap();
    assert!(!cookies.is_empty());
    assert!(
        cookies.iter().all(|c| c["domain"] == "127.0.0.1"),
        "vendor host only: {cookies:?}"
    );

    // The only sign-in the vendor saw was the operator's; AH's part was the
    // chooser and consent.
    let report = fixture.report().await;
    assert_eq!(count(&report.sign_ins, "google"), 1);
    assert_eq!(count(&report.consents_approved, "google"), 1);
    assert_eq!(count(&report.credentials_issued, "google"), 1);
}

/// A different Google account than the one requested is refused, not captured.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn login_gemini_refuses_a_browser_signed_in_as_another_account() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let profile = TempDir::new().unwrap();
    let redirect = redirect_uri_arg(free_port());
    // Ask for an account the fixture session will not be.
    let mut cmd = env.login_as(
        "someone-else@example.com",
        &fixture.base,
        "gemini",
        "work",
        &gemini_args(profile.path().to_str().unwrap(), &redirect),
    );
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn ah");
    let (lines_tx, lines_rx) = mpsc::channel::<String>();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = lines_rx.recv_timeout(remaining).expect("the prompt");
        if line.contains("press Enter") {
            break;
        }
    }
    OperatorInTheSameBrowser::sign_in(profile.path(), FIXTURE_EMAIL, FIXTURE_PASSWORD).await;
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    let status = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();
    assert_eq!(status.status.code(), Some(1));
    assert!(!env.creds_dir().join("keys").exists(), "nothing was stored");
    assert_eq!(
        count(&fixture.report().await.credentials_issued, "google"),
        0
    );
}

/// The human operator, played by the test: attach to the browser the command
/// started (its DevTools port is in the profile directory) and fill in the
/// sign-in form in the page. This is the operator's step; the command under test
/// never does it.
struct OperatorInTheSameBrowser;

impl OperatorInTheSameBrowser {
    async fn sign_in(profile: &Path, email: &str, password: &str) {
        let port_file = profile.join("DevToolsActivePort");
        let deadline = Instant::now() + Duration::from_secs(30);
        let ws_url = loop {
            if let Ok(text) = std::fs::read_to_string(&port_file) {
                let mut lines = text.lines();
                if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                    break format!("ws://127.0.0.1:{}{path}", port.trim());
                }
            }
            assert!(
                Instant::now() < deadline,
                "the command's browser never opened DevTools"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let (mut socket, _) = tokio_tungstenite::connect_async(ws_url).await.expect("attach");
        let mut next_id = 0u64;
        let mut call = |method: &str, params: Value, session: Option<&str>| {
            next_id += 1;
            let mut request = json!({ "id": next_id, "method": method, "params": params });
            if let Some(session) = session {
                request["sessionId"] = json!(session);
            }
            (next_id, request)
        };

        async fn send(
            socket: &mut tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
            id: u64,
            request: Value,
        ) -> Value {
            socket.send(Message::text(request.to_string())).await.unwrap();
            loop {
                let frame = socket.next().await.expect("socket open").expect("frame");
                let Message::Text(text) = frame else { continue };
                let message: Value = serde_json::from_str(text.as_str()).unwrap();
                if message["id"].as_u64() == Some(id) {
                    return message["result"].clone();
                }
            }
        }

        let (id, request) = call("Target.getTargets", json!({}), None);
        let targets = send(&mut socket, id, request).await;
        let target = targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["type"] == "page")
            .expect("a page target");
        let (id, request) = call(
            "Target.attachToTarget",
            json!({ "targetId": target["targetId"], "flatten": true }),
            None,
        );
        let attached = send(&mut socket, id, request).await;
        let session = attached["sessionId"].as_str().unwrap().to_string();

        let state = "document.querySelector('[data-testid=identifier-title]') ? 'identifier' : \
                     document.querySelector('[data-testid=password-title]') ? 'password' : \
                     document.querySelector('[data-testid=account-chip]') ? 'done' : 'other'";
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (id, request) = call(
                "Runtime.evaluate",
                json!({ "expression": state, "returnByValue": true }),
                Some(&session),
            );
            let result = send(&mut socket, id, request).await;
            let step = result["result"]["value"].as_str().unwrap_or("other").to_string();
            let fill = match step.as_str() {
                "done" => return,
                "identifier" => Some(format!(
                    "(() => {{ const f = document.forms[0]; \
                     f.querySelector('[name=email]').value = {}; f.submit(); }})()",
                    serde_json::to_string(email).unwrap()
                )),
                "password" => Some(format!(
                    "(() => {{ const f = document.forms[0]; \
                     f.querySelector('[name=password]').value = {}; f.submit(); }})()",
                    serde_json::to_string(password).unwrap()
                )),
                _ => None,
            };
            if let Some(expression) = fill {
                let (id, request) = call(
                    "Runtime.evaluate",
                    json!({ "expression": expression }),
                    Some(&session),
                );
                send(&mut socket, id, request).await;
                // Let the submitted form navigate before looking again.
                tokio::time::sleep(Duration::from_millis(500)).await;
            } else {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(
                Instant::now() < deadline,
                "the operator's sign-in did not finish"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Review hardening: an unattended wait ends, and the browser inherits no secret
// ---------------------------------------------------------------------------

/// The sign-in prompt is answered by nobody, but standard input stays open (a
/// terminal nobody is at, a pipe nobody closes). The command must not wait
/// forever and must not continue on its own: it stops with exit 3 after
/// `--operator-wait`, stores nothing, and the Google fixture saw no sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_gemini_stops_when_nobody_confirms_within_the_operator_wait() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let profile = TempDir::new().unwrap();
    let redirect = redirect_uri_arg(free_port());
    let mut args = gemini_args(profile.path().to_str().unwrap(), &redirect);
    args.extend(["--operator-wait", "3"]);
    let mut cmd = env.login(&fixture.base, "gemini", "work", &args);
    // Open, silent standard input, held by the test for the whole run.
    cmd.stdin(Stdio::piped());
    let started = Instant::now();
    let held_open = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = held_open.clone();
    let output = tokio::task::spawn_blocking(move || {
        let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        *slot.lock().unwrap() = child.stdin.take();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "the wait ended on its own"
    );
    drop(held_open);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    let doc: Value = serde_json::from_str(&stdout).expect("failure document");
    assert_eq!(doc["reason"], "operator-login-required");
    assert!(stderr.contains("nobody confirmed"), "{stderr}");
    assert!(!env.creds_dir().join("keys").exists(), "nothing was stored");
    let report = fixture.report().await;
    assert_eq!(count(&report.sign_ins, "google"), 0);
    assert_eq!(count(&report.credentials_issued, "google"), 0);
}

/// The password and the vault passphrase reach `ah` through the environment;
/// the browser it starts (which loads a third party's pages) must inherit
/// neither. A wrapper around the real Chromium records the environment the
/// browser process was started with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_does_not_hand_the_password_or_passphrase_to_the_browser_process() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let wrapper_dir = TempDir::new().unwrap();
    let seen = wrapper_dir.path().join("browser-env.txt");
    let wrapper = wrapper_dir.path().join("chromium-wrapper.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nenv > '{}'\nexec '{}' \"$@\"\n",
            seen.display(),
            chromium().display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut cmd = env.ah();
    cmd.args([
        "credentials",
        "--json",
        "login",
        "--provider",
        "cursor",
        "--account",
        "env-check",
        "--email",
        FIXTURE_EMAIL,
        "--vendor-base",
        &fixture.base,
        "--headless",
        "--executor",
        EXECUTOR,
        "--browser-bin",
    ])
    .arg(&wrapper);
    let run = run(cmd).await;
    check_success(
        &run,
        "cursor",
        "env-check",
        &[("cursor-cli", "long-lived-issued-token", "shared")],
    );
    let browser_env = std::fs::read_to_string(&seen).expect("the wrapper ran");
    assert!(
        browser_env.contains("AH_MINT_BROWSER_ARGS="),
        "the wrapper recorded the environment of the browser process"
    );
    for secret in [
        FIXTURE_PASSWORD,
        PASSPHRASE,
        "AH_LOGIN_PASSWORD",
        "AH_VAULT_PASSPHRASE",
    ] {
        assert!(
            !browser_env.contains(secret),
            "the browser process inherited a secret ({secret})"
        );
    }
}

/// A process whose command line mentions `needle` (read from /proc).
fn process_mentioning(needle: &str) -> bool {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok())
        .any(|cmdline| String::from_utf8_lossy(&cmdline).contains(needle))
}

/// A login that fails after the browser is up (the vendor rejects the password)
/// must still release the managed profile's lock and end the browser: the same
/// profile is usable at once, and no browser is left running on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_login_releases_the_managed_profile_and_ends_the_browser() {
    let fixture = Fixture::start().await;
    let env = Env::new();
    let profile = env.profiles.path().join("fail-profile");
    std::fs::create_dir_all(profile.join("browsers/chromium")).unwrap();
    agent_browser_profiles::ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: "fail-profile".to_string(),
        ..agent_browser_profiles::ProfileMetadata::default()
    }
    .write_to(profile.join("metadata.json"))
    .unwrap();
    let mut cmd = env.login(
        &fixture.base,
        "cursor",
        "work",
        &["--browser-profile", "fail-profile"],
    );
    cmd.env("AH_LOGIN_PASSWORD", "not the password");
    let failed = run(cmd).await;
    assert_eq!(failed.code, 1, "{}", failed.all());
    assert!(
        !profile.join(".ah-browser.lock").exists(),
        "the lock is released on the failure path"
    );
    assert!(
        !process_mentioning(&profile.display().to_string()),
        "no browser is left running on the profile"
    );
    let again = run(env.login(
        &fixture.base,
        "cursor",
        "work",
        &["--browser-profile", "fail-profile"],
    ))
    .await;
    assert_eq!(again.code, 0, "{}", again.all());
}
