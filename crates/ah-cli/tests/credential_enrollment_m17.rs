// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! Credential-Automation M17: the production entry point of the post-login
//! hard-credential enrollment drivers, `ah credentials enroll --request <id>`
//! (`specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5, § 1.5.1).
//!
//! Each test runs the flow the way a developer does: an Add-account login
//! request is created over the real REST route of an in-process
//! `ah-rest-server` (which records the enrollment intent), the login is
//! completed over the real transition route (which keeps the intent and
//! names the command), and then the real `ah` binary, in an isolated
//! `AH_HOME`, consumes the intent:
//!
//! * `test_enroll_command_seals_a_passkey_and_a_totp_seed` — passkey and
//!   TOTP, in a real Chromium over the account's Agent Browser Profile that
//!   the test signed in to the mock relying party (`ah-cred-test-server`).
//!   The RP then verifies an assertion signed with the sealed passkey and
//!   accepts a later sign-in whose TOTP code comes from the sealed seed.
//! * `test_enroll_command_failed_ceremony_keeps_the_intent` — the provider
//!   refuses the passkey: the command fails, nothing is sealed, and the
//!   intent stays recorded.
//! * `test_email_enrollment_mints_an_inbound_address` — the email channel:
//!   the command registers the account's login mailbox over the M23
//!   `/api/v1/login-mailboxes` route, and Claude login mail sent to the
//!   minted address reaches that account's pending login.
//! * `test_email_enrollment_of_an_account_with_a_mailbox_is_refused`.
//!
//! The browser runs `--headless` (the command accepts that only against a
//! loopback mock, which is what it is here); no person watches a test.
//!
//! # Fakes, and why each is justified
//!
//! * **The provider** is the mock relying party: a real provider account
//!   cannot be used hermetically. It verifies a registration and later
//!   assertions and TOTP codes as an RP does, so a credential that was not
//!   genuinely established is rejected. Real-provider acceptance is the
//!   gated M15 suite.
//! * **The developer's sign-in** in the login window is a scripted sign-in
//!   over CDP into the same profile directory the login session would use:
//!   the login surface (Sway + noVNC) is not what M17 verifies. Like the
//!   login session, it keeps cookies under Chromium's basic password store,
//!   which the enrollment browser uses as well.
//! * **DNS** (`FixtureDns`, in the shared mailbox fixtures) and **Anthropic's
//!   login mail** (a fixture message from the built-in Claude sender domain),
//!   as in the M23 suites.
//!
//! Every fixture value is invented; the test log records commands and
//! outcomes with the login address replaced by `<redacted>`.

#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_authenticator::{AuthenticatorService, FactorChallenge, RecordingAuditSink, TrustLevel};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::cdp_enrollment::{BrowserWindow, CdpBrowser, ChromiumLaunch};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::enrollment::{EnrollFactor, load_intent};
use ah_credentials::inbound_address::AddressTemplate;
use ah_credentials::login_driver::{HttpLoginTransport, capture_setup_token};
use ah_credentials::storage::{load_registry, save_registry};
use ah_credentials::two_factor::{
    AuthenticatorChallengeHook, AutonomyPolicy, RecordingLoginRequestSink, VaultTwoFactorStore,
    registry_with_vault_factor,
};
use ah_credentials::types::{Account, AccountRegistry, AgentSoftware};
use base64::Engine as _;
use inbound_email_support::{MAIL_DOMAIN, TestLog};
use login_mailboxes_support::*;
use reqwest::StatusCode;

const KEY: &str = "lm-enroll-key-7c1d2e";
const USER: &str = "enroll-user";
const SERVER_NAME: &str = "enroll-hub";
const PASSPHRASE: &str = "fixture-vault-passphrase";
/// The invented sign-in identity of the mock account.
const FIXTURE_EMAIL: &str = "alice@mail.example.test";
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// An isolated `ah` client home plus the login-surface registry directory
/// the server records intents in.
struct ClientHome {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl ClientHome {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        for sub in ["home", "ah-home", "state", "login-surfaces", "profiles"] {
            std::fs::create_dir_all(root.join(sub)).expect("create home dirs");
        }
        Self { _dir: dir, root }
    }

    fn sidecars(&self) -> PathBuf {
        self.root.join("login-surfaces")
    }

    /// The managed Agent Browser Profile of `account`, with its Chromium
    /// user-data directory (the one the login session signs in).
    fn profile(&self, account: &str) -> PathBuf {
        let profile = self.root.join("profiles").join(account);
        std::fs::create_dir_all(profile.join("browsers").join("chromium"))
            .expect("create the profile");
        profile
    }

    fn credentials_config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.root.join("ah-home").join("credentials")),
            ..CredentialsConfig::default()
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.args(args)
            .env("HOME", self.root.join("home"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("AH_LOGIN_SURFACE_REGISTRY_DIR", self.sidecars())
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("AH_API_KEY")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(Stdio::null());
        cmd
    }

    async fn run(&self, args: &[&str], log: &mut TestLog, secrets: &[String]) -> Output {
        let mut cmd = self.command(args);
        let output = tokio::task::spawn_blocking(move || cmd.output())
            .await
            .expect("join")
            .expect("run ah");
        let redact = |text: &[u8]| {
            secrets.iter().fold(
                String::from_utf8_lossy(text).into_owned(),
                |text, secret| text.replace(secret.as_str(), "<redacted>"),
            )
        };
        log.record(format!(
            "$ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            output.status.code(),
            redact(&output.stdout),
            redact(&output.stderr),
        ));
        output
    }

    async fn add_account(&self, name: &str, agent: AgentSoftware) {
        let config = self.credentials_config();
        let mut registry = load_registry(&config).await.unwrap_or_else(|_| AccountRegistry::new());
        registry.add_account(Account::new(name.to_string(), agent));
        save_registry(&config, &registry).await.expect("save the registry");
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

/// The AH server, with the login-surface registry directory of `home`.
async fn start_server(home: &ClientHome) -> Replica {
    // The server reads it when it records an intent.
    std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", home.sidecars());
    let database = home.root.join("enroll-server.sqlite").display().to_string();
    Box::pin(Replica::start(&ServerSetup::single_user(
        &database,
        &[(KEY, USER)],
    )))
    .await
}

/// Create an Add-account login request over the server's REST route;
/// returns its id.
async fn create_login_request(server: &Replica, body: serde_json::Value) -> String {
    let created: serde_json::Value = reqwest::Client::new()
        .post(format!("{}/api/v1/login-requests", server.base))
        .header("Authorization", format!("ApiKey {KEY}"))
        .json(&body)
        .send()
        .await
        .expect("create the login request")
        .error_for_status()
        .expect("the login request is created")
        .json()
        .await
        .expect("login request json");
    created["id"].as_str().expect("request id").to_string()
}

/// Complete the login over the server's transition route, as the WebUI does
/// once the developer signed in; returns the response message.
async fn complete_login(server: &Replica, request_id: &str) -> String {
    let body: serde_json::Value = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/login-requests/{request_id}/transition",
            server.base
        ))
        .header("Authorization", format!("ApiKey {KEY}"))
        .json(&serde_json::json!({ "status": "completed" }))
        .send()
        .await
        .expect("complete the login request")
        .error_for_status()
        .expect("the login request completes")
        .json()
        .await
        .expect("transition json");
    assert_eq!(body["status"], "completed");
    body["message"].as_str().unwrap_or_default().to_string()
}

/// Spawn the mock relying party; returns its base URL as the browser must
/// see it (`localhost`: Chromium refuses a bare IP as a WebAuthn RP id).
async fn spawn_mock(config: ServerConfig) -> (String, String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let (local, handle) = serve(SocketAddr::from(([127, 0, 0, 1], 0)), state)
        .await
        .expect("spawn mock provider");
    let base = format!("http://{local}");
    let origin = base.replace("127.0.0.1", "localhost");
    (base, origin, handle)
}

fn chromium() -> PathBuf {
    ChromiumLaunch::find_executable()
        .expect("no Chromium found (AH_CHROMIUM_EXECUTABLE, PLAYWRIGHT_CHROMIUM_EXECUTABLE, PATH)")
}

/// The developer's sign-in in the login window: sign in to the mock account
/// in `profile`'s Chromium data, then close the browser (the login session
/// is reaped on completion), leaving the session cookie in the profile.
async fn sign_in_in_profile(profile: &Path, origin: &str) {
    let launch = ChromiumLaunch::new(
        chromium(),
        profile.join("browsers").join("chromium"),
        BrowserWindow::Headless,
    );
    let url = format!("{origin}/account/signin?next=/account/security/passkey");
    tokio::task::spawn_blocking(move || {
        let browser = CdpBrowser::launch(&launch)?;
        browser.navigate(&url)?;
        browser.wait_for_any(&["[data-testid=username]"], STEP_TIMEOUT)?;
        browser.fill("[data-testid=username]", FIXTURE_EMAIL)?;
        browser.fill("[data-testid=password]", "fixture-password")?;
        browser.click("[data-testid=submit]")?;
        browser.wait_for_any(&["[data-testid=passkey-title]"], STEP_TIMEOUT)?;
        browser.close()
    })
    .await
    .expect("join")
    .expect("sign in to the mock account in the profile");
}

/// The page contract of the mock RP, written to a file for `--pages`.
fn write_pages(home: &ClientHome, origin: &str) -> String {
    let pages = serde_json::json!({
        "passkey": {
            "rp_id": "localhost",
            "origin": origin,
            "url": format!("{origin}/account/security/passkey"),
            "start": "[data-testid=add-passkey]",
            "success": "[data-testid=passkey-added]",
            "failure": "[data-testid=passkey-error]",
            "label": "passkey-1",
            "timeout_seconds": STEP_TIMEOUT.as_secs(),
        },
        "totp": {
            "origin": origin,
            "url": format!("{origin}/account/security/totp/setup"),
            "otpauth_uri": "[data-testid=totp-setup-uri]",
            "setup_key": "[data-testid=totp-setup-key]",
            "code_input": "[data-testid=totp-setup-code]",
            "submit": "[data-testid=totp-setup-submit]",
            "success": "[data-testid=totp-setup-done]",
            "failure": "[data-testid=totp-setup-error]",
            "timeout_seconds": STEP_TIMEOUT.as_secs(),
        },
    });
    let path = home.root.join("mock-pages.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&pages).unwrap()).expect("write pages");
    path.display().to_string()
}

async fn rp_enrollments(base: &str) -> serde_json::Value {
    reqwest::get(format!("{base}/api/account/enrollments"))
        .await
        .expect("enrollments")
        .json()
        .await
        .expect("enrollments json")
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// ---------------------------------------------------------------------------
// Passkey + TOTP through the browser
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_enroll_command_seals_a_passkey_and_a_totp_seed() {
    let mut log = TestLog::new("enroll-command-passkey-and-totp");
    let home = ClientHome::new();
    let server = start_server(&home).await;
    // The password sign-in demands a TOTP step once the account has one.
    let (base, origin, _mock) = spawn_mock(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    let account = "cursor-main";
    let profile = home.profile(account);

    // 1. The Add-account request with "keep signed in" (passkey + TOTP).
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "cursor",
            "profilePath": profile.display().to_string(),
            "purpose": "persistent_account",
            "autonomy": "stored_factors",
            "enroll": ["passkey", "totp"],
        }),
    )
    .await;
    // 2. The developer signs in, and the login completes on the server: the
    //    intent is kept for the drivers and the response names the command.
    sign_in_in_profile(&profile, &origin).await;
    let message = complete_login(&server, &request_id).await;
    log.record(format!("completion message: {message}"));
    assert!(
        message.contains(&format!("ah credentials enroll --request {request_id}")),
        "{message}"
    );
    assert!(
        load_intent(&home.sidecars(), &request_id).unwrap().is_some(),
        "completion leaves the intent for the drivers"
    );

    // 3. The production entry point consumes it.
    let pages = write_pages(&home, &origin);
    let browser = chromium().display().to_string();
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--pages",
                &pages,
                "--browser",
                &browser,
                "--headless",
                "--json",
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(
        output.status.success(),
        "enroll succeeds: {}",
        text(&output)
    );
    let outcome: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the outcome is JSON");
    assert_eq!(outcome["request_id"], request_id.as_str());
    assert_eq!(outcome["account"], account);
    let enrolled = outcome["enrolled"].as_array().expect("enrolled");
    assert_eq!(enrolled.len(), 2, "{outcome}");
    assert_eq!(enrolled[0]["factor"], "passkey");
    assert_eq!(enrolled[1]["factor"], "totp");
    assert_eq!(
        enrolled[1]["confirmed"], true,
        "the provider confirmed the seed"
    );
    let all = text(&output);
    for secret_marker in ["otpauth", "secret=", "private_key", "BEGIN"] {
        assert!(
            !all.contains(secret_marker),
            "the output carries no {secret_marker}"
        );
    }
    assert_eq!(
        load_intent(&home.sidecars(), &request_id).unwrap(),
        None,
        "the intent is consumed once both credentials are sealed"
    );

    // 4. Both credentials are sealed in the vault...
    let config = home.credentials_config();
    let store = VaultTwoFactorStore::new(config.clone(), PASSPHRASE);
    let factors = store.list(account).await.expect("list factors");
    let credential_id = enrolled[0]["credential_id_b64"].as_str().expect("credential id");
    assert!(
        factors.iter().any(|f| f.kind == "passkey"
            && f.credential_id.as_deref() == Some(credential_id)
            && f.origin.as_deref() == Some(origin.as_str())),
        "{factors:?}"
    );
    assert!(factors.iter().any(|f| f.kind == "totp"), "{factors:?}");

    // ...the RP registered exactly that passkey and turned TOTP on...
    let rp = rp_enrollments(&base).await;
    assert_eq!(rp["passkeys"], serde_json::json!([credential_id]), "{rp}");
    assert_eq!(rp["totp_active"], true, "{rp}");

    // ...an assertion signed with the SEALED key is accepted...
    let http = reqwest::Client::new();
    let challenge: serde_json::Value = http
        .get(format!("{base}/webauthn/assert-challenge"))
        .query(&[("credential_id", credential_id)])
        .send()
        .await
        .expect("challenge")
        .json()
        .await
        .expect("challenge json");
    let challenge_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(challenge["challenge"].as_str().expect("challenge"))
        .expect("decode challenge");
    let response = store
        .authenticator(account, "passkey-1", Arc::new(RecordingAuditSink::new()))
        .satisfy(&FactorChallenge::webauthn(account, challenge_bytes))
        .await
        .expect("sign with the sealed passkey");
    let assertion: serde_json::Value =
        serde_json::from_str(&response.take_value().expect("assertion")).expect("assertion json");
    let verdict = http
        .post(format!("{base}/webauthn/assert"))
        .json(&assertion)
        .send()
        .await
        .expect("assert");
    let status = verdict.status();
    let body: serde_json::Value = verdict.json().await.expect("assert json");
    assert!(status.is_success() && body["ok"] == true, "{status} {body}");

    // ...and a later sign-in passes the RP's TOTP step with a code from the
    // sealed seed.
    let registry = registry_with_vault_factor(
        store.authenticator(account, "totp", Arc::new(RecordingAuditSink::new())),
        TrustLevel::StoredSecret,
    );
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, account, &policy, &requests);
    let captured =
        capture_setup_token(&HttpLoginTransport::new().expect("transport"), &base, &hook)
            .await
            .expect("a code from the sealed seed passes the RP's TOTP step");
    assert!(captured.access_token.contains("mock-password-token-"));
    log.record("passkey assertion and TOTP sign-in accepted by the RP");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_enroll_command_failed_ceremony_keeps_the_intent() {
    let mut log = TestLog::new("enroll-command-failed-ceremony");
    let home = ClientHome::new();
    let server = start_server(&home).await;
    // An attestation-enforcing provider refuses the non-attested passkey.
    let (base, origin, _mock) = spawn_mock(ServerConfig {
        attestation_required: true,
        ..Default::default()
    })
    .await;
    let account = "chatgpt-main";
    let profile = home.profile(account);
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "chatgpt",
            "profilePath": profile.display().to_string(),
            "purpose": "persistent_account",
            "autonomy": "stored_factors",
            "enroll": ["passkey"],
        }),
    )
    .await;
    sign_in_in_profile(&profile, &origin).await;
    complete_login(&server, &request_id).await;

    let pages = write_pages(&home, &origin);
    let browser = chromium().display().to_string();
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--pages",
                &pages,
                "--browser",
                &browser,
                "--headless",
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(
        !output.status.success(),
        "a refused passkey fails the command"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("refused the passkey"), "{stderr}");
    assert!(
        stderr.contains("kept"),
        "the error says the intent is kept: {stderr}"
    );
    let kept = load_intent(&home.sidecars(), &request_id)
        .unwrap()
        .expect("the intent stays recorded");
    assert_eq!(kept.enroll, vec![EnrollFactor::Passkey]);
    assert!(
        VaultTwoFactorStore::new(home.credentials_config(), PASSPHRASE)
            .list(account)
            .await
            .unwrap()
            .is_empty(),
        "nothing is sealed"
    );
    assert_eq!(
        rp_enrollments(&base).await["passkeys"],
        serde_json::json!([])
    );

    // A headless run at a non-loopback provider is refused before any
    // browser opens (enrollment at a provider runs in a visible window).
    let pages_file = home.root.join("remote-pages.json");
    std::fs::write(
        &pages_file,
        serde_json::to_vec(&serde_json::json!({
            "passkey": {
                "rp_id": "provider.example",
                "origin": "https://provider.example",
                "url": "https://provider.example/security/passkeys",
                "success": "[data-added]",
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let remote = pages_file.display().to_string();
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--pages",
                &remote,
                "--browser",
                &browser,
                "--headless",
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(!output.status.success());
    assert!(text(&output).contains("loopback mock"), "{}", text(&output));
    assert!(load_intent(&home.sidecars(), &request_id).unwrap().is_some());
}

// ---------------------------------------------------------------------------
// Email channel
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_email_enrollment_mints_an_inbound_address() {
    let mut log = TestLog::new("email-enrollment-mints-an-inbound-address");
    let home = ClientHome::new();
    let server = start_server(&home).await;
    let account = "claude-work";
    home.add_account(account, AgentSoftware::Claude).await;
    home.add_server(&server.base, &mut log).await;

    // The Add-account request with the email channel chosen, completed.
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": format!("/profiles.example.test/{account}"),
            "purpose": "persistent_account",
            "autonomy": "plus_email",
            "enroll": ["email_channel"],
        }),
    )
    .await;
    let message = complete_login(&server, &request_id).await;
    assert!(message.contains("ah credentials enroll"), "{message}");

    // The production entry point registers the mailbox through M23. No
    // browser is needed (none is passed) and no vault passphrase.
    let output = {
        let mut cmd = home.command(&[
            "credentials",
            "enroll",
            "--request",
            &request_id,
            "--server",
            SERVER_NAME,
            "--json",
        ]);
        cmd.env_remove("AH_VAULT_PASSPHRASE");
        tokio::task::spawn_blocking(move || cmd.output())
            .await
            .expect("join")
            .expect("run ah")
    };
    let outcome: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("enroll succeeds with JSON: {:?}", output.status));
    assert!(output.status.success());
    let address = outcome["enrolled"][0]["mailbox"]["address"]
        .as_str()
        .expect("the minted address")
        .to_string();
    log.record(format!(
        "enroll: status={:?} outcome factors={}",
        output.status.code(),
        outcome["enrolled"].as_array().map_or(0, Vec::len)
    ));
    assert_eq!(outcome["account"], account);
    assert_eq!(outcome["enrolled"][0]["factor"], "email_channel");
    assert_eq!(
        outcome["enrolled"][0]["mailbox"]["server"].as_str(),
        Some(server.base.trim_end_matches('/'))
    );
    assert_eq!(
        load_intent(&home.sidecars(), &request_id).unwrap(),
        None,
        "the intent is consumed"
    );

    // The address is the server's credential-bearing login address for the
    // account's slug.
    let template = AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template");
    let parsed = template.parse(&address).expect("the minted address parses");
    assert_eq!(parsed.purpose_name(), "login");
    assert_eq!(parsed.slug.as_ref().map(|s| s.as_str()), Some(account));

    // The server holds the mailbox for the account; the local account records
    // the server (so `ah credentials remove` revokes there).
    let owner = server.api_key(KEY);
    let view = owner.get(account).await.expect(StatusCode::OK);
    assert_eq!(view.body["account"], account);
    let local = load_registry(&home.credentials_config()).await.expect("reload the registry");
    let local = local.find_account(account).expect("the account");
    assert_eq!(
        local.login_mailbox_server.as_deref(),
        Some(server.base.trim_end_matches('/'))
    );

    // The M23 inbound path: a Claude login mail to the address reaches this
    // account's pending login and only its owner takes the link.
    let opened = owner.open(account, "claude").await.expect(StatusCode::CREATED);
    let nonce = opened.body["nonce"].as_str().expect("nonce").to_string();
    let link = fresh_link();
    let delivered = server.deliver(&login_mail(CLAUDE_SENDER, &link), &address).await;
    log.record(format!("delivery outcome: {delivered}"));
    assert_eq!(delivered, "delivered");
    let taken = owner.take(account, &nonce).await.expect(StatusCode::OK);
    assert_eq!(taken.body["link"].as_str(), Some(link.as_str()));
}

/// A second enrollment of the same account does not silently mint a second
/// mailbox: the server's `login-mailbox-exists` refusal fails the command,
/// and the intent stays for the operator (who rotates instead).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_email_enrollment_of_an_account_with_a_mailbox_is_refused() {
    let mut log = TestLog::new("email-enrollment-existing-mailbox");
    let home = ClientHome::new();
    let server = start_server(&home).await;
    let account = "claude-work";
    home.add_account(account, AgentSoftware::Claude).await;
    home.add_server(&server.base, &mut log).await;
    server.api_key(KEY).setup(account).await.expect(StatusCode::CREATED);

    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": format!("/profiles.example.test/{account}"),
            "purpose": "persistent_account",
            "autonomy": "plus_email",
            "enroll": ["email_channel"],
        }),
    )
    .await;
    complete_login(&server, &request_id).await;
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--server",
                SERVER_NAME,
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(
        !output.status.success(),
        "an existing mailbox refuses the enrollment"
    );
    assert!(
        text(&output).contains("login-mailbox-exists"),
        "{}",
        text(&output)
    );
    assert!(load_intent(&home.sidecars(), &request_id).unwrap().is_some());
}

/// An intent that also asks for the long-lived token mint is refused before
/// anything runs: the mint is M20's, and nothing is half-done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_enroll_command_refuses_an_intent_with_a_token_mint() {
    let mut log = TestLog::new("enroll-command-token-mint");
    let home = ClientHome::new();
    let server = start_server(&home).await;
    let account = "claude-work";
    home.add_account(account, AgentSoftware::Claude).await;
    home.add_server(&server.base, &mut log).await;
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": format!("/profiles.example.test/{account}"),
            "purpose": "mint_issued_token",
            "autonomy": "plus_email",
            "enroll": ["email_channel"],
        }),
    )
    .await;
    complete_login(&server, &request_id).await;
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--server",
                SERVER_NAME,
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(!output.status.success());
    assert!(text(&output).contains("M20"), "{}", text(&output));
    assert!(load_intent(&home.sidecars(), &request_id).unwrap().is_some());
    server.api_key(KEY).get(account).await.expect(StatusCode::NOT_FOUND);
}
