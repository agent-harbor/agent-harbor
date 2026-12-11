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

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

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
use ah_cred_test_server::consent::{ConsentScript, ConsentVariant};
use ah_cred_test_server::inference::{InferenceReply, InferenceScript};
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
/// Browser flags the token mint's own Chromium needs in the build sandbox.
const MINT_BROWSER_ARGS: &str = "--no-sandbox --disable-gpu --disable-dev-shm-usage --no-zygote";

/// The switches that keep every Chromium of this test off the OS keystore.
///
/// On macOS Chromium reads its Safe Storage key from the login Keychain
/// (`--password-store` selects a Linux backend only). A test must not touch
/// the developer's Keychain, and a locked one (an SSH or CI session) leaves a
/// headless browser answering no CDP command. The mock keychain is a fixed
/// key, so the sign-in browser below and the CLI's enrollment and mint
/// browsers still read each other's cookies, which is the property under
/// test. Elsewhere `--password-store=basic`, which the product passes, is the
/// same choice.
/// https://source.chromium.org/chromium/chromium/src/+/main:components/os_crypt/sync/keychain_password_mac.mm
fn keychain_free_args() -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec!["--use-mock-keychain".to_string()]
    } else {
        Vec::new()
    }
}

/// `AH_MINT_BROWSER_ARGS` for the CLI: what its browsers need in the build
/// sandbox, and [`keychain_free_args`].
fn cli_browser_args() -> String {
    std::iter::once(MINT_BROWSER_ARGS.to_string())
        .chain(keychain_free_args())
        .collect::<Vec<_>>()
        .join(" ")
}
/// The invented organization the mock consent page names for the account.
const FIXTURE_ORG: &str = "org-fixture-0001";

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
            .env_remove("AH_MINT_CONSENT_URL")
            .env_remove("AH_MINT_PROBE_BASE_URL")
            // The token mint and the enrollment start their own browsers;
            // the build sandbox cannot run Chromium's own sandbox (the CDP
            // mint suites set the same), and on macOS they must stay off the
            // developer's Keychain ([`keychain_free_args`]).
            .env("AH_MINT_BROWSER_ARGS", cli_browser_args())
            .stdin(Stdio::null());
        cmd
    }

    /// Create the hermetic `ah-vault` the CLI opens from `AH_HOME`.
    fn init_vault(&self) {
        let dir = self.root.join("ah-home").join("credentials");
        std::fs::create_dir_all(&dir).expect("credentials dir");
        let mut vault = ah_vault::Vault::open(&dir);
        vault
            .create_first_device(PASSPHRASE, "enroll-test-device")
            .expect("create the vault");
    }

    async fn run(&self, args: &[&str], log: &mut TestLog, secrets: &[String]) -> Output {
        let mut cmd = self.command(args);
        let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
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
    let (_state, base, origin, handle) = spawn_mock_with_state(config).await;
    (base, origin, handle)
}

/// [`spawn_mock`], also returning the provider's state so a test can script
/// it and read what it saw (consent approvals, probes, inference calls).
async fn spawn_mock_with_state(
    config: ServerConfig,
) -> (AppState, String, String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let (local, handle) = serve(SocketAddr::from(([127, 0, 0, 1], 0)), state.clone())
        .await
        .expect("spawn mock provider");
    let base = format!("http://{local}");
    let origin = base.replace("127.0.0.1", "localhost");
    (state, base, origin, handle)
}

fn chromium() -> PathBuf {
    ChromiumLaunch::find_executable()
        .expect("no Chromium found (AH_CHROMIUM_EXECUTABLE, PLAYWRIGHT_CHROMIUM_EXECUTABLE, PATH)")
}

/// The developer's sign-in in the login window: sign in to the mock account
/// in `profile`'s Chromium data, then close the browser (the login session
/// is reaped on completion), leaving the session cookie in the profile.
async fn sign_in_in_profile(profile: &Path, origin: &str) {
    let mut launch = ChromiumLaunch::new(
        chromium(),
        profile.join("browsers").join("chromium"),
        BrowserWindow::Headless,
    );
    launch.extra_args.extend(keychain_free_args());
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

/// The mock RP accepts an assertion signed with the SEALED passkey
/// `credential_id` of `account` (the private key never leaves the vault: the
/// store's authenticator signs the RP's challenge).
async fn assert_sealed_passkey_accepted(
    base: &str,
    store: &VaultTwoFactorStore,
    account: &str,
    credential_id: &str,
) {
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
}

/// A fresh password sign-in at the mock RP, whose TOTP step is answered by a
/// code from the SEALED seed through the production authenticator hook (the
/// autonomy policy and audit trail included). Returns the session token the
/// sign-in captured.
async fn sign_in_with_sealed_totp(
    base: &str,
    store: &VaultTwoFactorStore,
    account: &str,
) -> ah_credentials::login_driver::CapturedCredential {
    let registry = registry_with_vault_factor(
        store.authenticator(account, "totp", Arc::new(RecordingAuditSink::new())),
        TrustLevel::StoredSecret,
    );
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, account, &policy, &requests);
    capture_setup_token(&HttpLoginTransport::new().expect("transport"), base, &hook)
        .await
        .expect("a code from the sealed seed passes the RP's TOTP step")
}

// ---------------------------------------------------------------------------
// Passkey + TOTP through the browser
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_enroll_command_seals_a_passkey_and_a_totp_seed() {
    let _env = env_snapshot::EnvSnapshot::take();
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
    assert_sealed_passkey_accepted(&base, &store, account, credential_id).await;

    // ...and a later sign-in passes the RP's TOTP step with a code from the
    // sealed seed.
    let captured = sign_in_with_sealed_totp(&base, &store, account).await;
    assert!(captured.access_token.contains("mock-password-token-"));
    log.record("passkey assertion and TOTP sign-in accepted by the RP");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_enroll_command_failed_ceremony_keeps_the_intent() {
    let _env = env_snapshot::EnvSnapshot::take();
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
#[serial_test::serial(env)]
async fn test_email_enrollment_mints_an_inbound_address() {
    let _env = env_snapshot::EnvSnapshot::take();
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
        tokio::task::spawn_blocking(move || cmd.reliable_output())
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
#[serial_test::serial(env)]
async fn test_email_enrollment_of_an_account_with_a_mailbox_is_refused() {
    let _env = env_snapshot::EnvSnapshot::take();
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
/// anything runs when the consent page to drive is not named: no real
/// provider's page is built in, and nothing is half-done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_enroll_command_refuses_an_intent_with_a_token_mint() {
    let _env = env_snapshot::EnvSnapshot::take();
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
    assert!(text(&output).contains("--consent-url"), "{}", text(&output));
    assert!(load_intent(&home.sidecars(), &request_id).unwrap().is_some());
    server.api_key(KEY).get(account).await.expect(StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// Setup-token mint, and the whole of goal scenario 2
// ---------------------------------------------------------------------------

/// `GET /api/v1/login-requests/{id}/enrollment`, as the WebUI's enrollment
/// step polls it: `(state, [(factor, status)], has_command)`.
async fn enrollment_status(
    server: &Replica,
    request_id: &str,
) -> (String, Vec<(String, String)>, bool) {
    let body: serde_json::Value = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/login-requests/{request_id}/enrollment",
            server.base
        ))
        .header("Authorization", format!("ApiKey {KEY}"))
        .send()
        .await
        .expect("get the enrollment status")
        .error_for_status()
        .expect("the enrollment status is served")
        .json()
        .await
        .expect("enrollment json");
    let factors = body["factors"]
        .as_array()
        .expect("factors")
        .iter()
        .map(|f| {
            (
                f["factor"].as_str().unwrap_or_default().to_string(),
                f["status"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    (
        body["state"].as_str().unwrap_or_default().to_string(),
        factors,
        body.get("command").is_some_and(|c| c.is_string()),
    )
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The token a registry launch file holds for `account` (agent claude).
fn registry_token(home: &ClientHome, account: &str) -> String {
    let path = home
        .root
        .join("ah-home")
        .join("credentials")
        .join("keys")
        .join(account)
        .join("claude.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read the launch file of {account}: {e}"));
    let start = text.find("sk-ant-oat01-mock-").expect("a mock-issued token");
    text[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// A real `ah agent start --agent claude --account <account>` launch whose
/// agent is a stand-in script: it records the SHA-256 of the
/// `CLAUDE_CODE_OAUTH_TOKEN` it was launched with (never the token), whether
/// `ANTHROPIC_API_KEY` leaked in, and what the mock provider's
/// `/v1/messages` answers when called with that token, which is how the real
/// agent talks to its provider. Returns the lines it recorded.
async fn launch_claude_agent(home: &ClientHome, account: &str, provider_base: &str) -> Vec<String> {
    let work = home.root.join("work");
    std::fs::create_dir_all(&work).expect("mkdir work");
    let observed = work.join("observed.txt");
    let _ = std::fs::remove_file(&observed);
    let agent = home.root.join("fake-claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
             {{\n\
             echo \"token_sha256=$(printf %s \"$CLAUDE_CODE_OAUTH_TOKEN\" | sha256sum | cut -d' ' -f1)\"\n\
             echo \"api_key=${{ANTHROPIC_API_KEY:-<empty>}}\"\n\
             curl -s --noproxy '*' -o /dev/null -D - -X POST \
               -H \"Authorization: Bearer $CLAUDE_CODE_OAUTH_TOKEN\" \
               -H 'content-type: application/json' -d '{{}}' \
               {provider_base}/v1/messages | tr -d '\\r' | grep -i '^HTTP\\|^anthropic-organization-id'\n\
             }} > \"{}\" 2>&1\n\
             exit 0\n",
            observed.display()
        ),
    )
    .expect("write the stand-in agent");
    if !work.join(".git").exists() {
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["config", "user.name", "Test"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            let out = Command::new("git")
                .args(&args)
                .current_dir(&work)
                .reliable_output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}");
        }
        std::fs::write(work.join("README.md"), "scratch\n").unwrap();
        for args in [vec!["add", "."], vec!["commit", "-q", "-m", "init"]] {
            let out = Command::new("git")
                .args(&args)
                .current_dir(&work)
                .reliable_output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}");
        }
    }
    let work_arg = work.display().to_string();
    let mut cmd = home.command(&[
        "agent",
        "start",
        "--no-sandbox",
        "--agent",
        "claude",
        "--no-record",
        "--non-interactive",
        "--working-copy",
        "in-place",
        "--cwd",
        &work_arg,
        "--account",
        account,
        "--prompt",
        "report the environment",
    ]);
    cmd.current_dir(&work)
        .env("_AH_TEST_HOME", home.root.join("home"))
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-api03-AMBIENT-FIXTURE-KEY")
        .env("AH_LOG_LEVEL", "error")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::task::spawn_blocking(move || cmd.reliable_output())
        .await
        .expect("join")
        .expect("run ah agent start");
    assert!(
        output.status.success(),
        "ah agent start --account {account} failed: {}",
        text(&output)
    );
    std::fs::read_to_string(&observed)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The M17 setup-token mint (`purpose: mint_issued_token`) through the
/// production entry point: the login request is created and completed over
/// REST, and `ah credentials enroll` runs the M20 CDP consent mint in a real
/// Chromium on the profile the login signed in, probes the token, stores it
/// as the shared `LongLivedIssuedToken` account `<account>-token` and seals it
/// in the vault. The mock provider issued exactly that token (SHA-256), saw
/// one approval for the signed-in account and one probe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_enrollment_completion_mints_a_setup_token() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("enrollment-completion-mints-a-setup-token");
    let home = ClientHome::new();
    home.init_vault();
    let server = start_server(&home).await;
    let (provider, base, origin, _mock) = spawn_mock_with_state(ServerConfig::default()).await;
    provider.set_consent_script(ConsentScript {
        orgs: [(FIXTURE_EMAIL.to_string(), FIXTURE_ORG.to_string())].into(),
        variant: ConsentVariant::Normal,
    });
    let account = "claude-main";
    let profile = home.profile(account);

    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": profile.display().to_string(),
            "purpose": "mint_issued_token",
            "autonomy": "stored_factors",
            "enroll": [],
        }),
    )
    .await;
    sign_in_in_profile(&profile, &origin).await;
    complete_login(&server, &request_id).await;
    assert_eq!(
        enrollment_status(&server, &request_id).await,
        (
            "pending".to_string(),
            vec![("setup_token".to_string(), "pending".to_string())],
            true
        )
    );

    let consent_url = format!("{origin}/consent/token");
    let browser = chromium().display().to_string();
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--browser",
                &browser,
                "--headless",
                "--consent-url",
                &consent_url,
                "--probe-url",
                &base,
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
    assert_eq!(outcome["account"], account);
    assert_eq!(
        outcome["enrolled"].as_array().map(Vec::len),
        Some(1),
        "{outcome}"
    );
    assert_eq!(
        outcome["enrolled"][0]["factor"], "issued_token",
        "{outcome}"
    );

    // The provider saw one approval for the signed-in account, issued one
    // token and probed it once.
    let report = provider.consent_report();
    assert_eq!(report.approvals, 1, "{report:?}");
    assert_eq!(report.issued.get(FIXTURE_EMAIL), Some(&1), "{report:?}");
    assert_eq!(report.probes.get(FIXTURE_EMAIL), Some(&1), "{report:?}");

    // What is stored is the token the provider issued, as a shared
    // LongLivedIssuedToken linked to the login's profile.
    let token_account = format!("{account}-token");
    let token = registry_token(&home, &token_account);
    assert_eq!(
        report.issued_sha256[FIXTURE_EMAIL],
        vec![sha256_hex(&token)]
    );
    let registry = load_registry(&home.credentials_config()).await.expect("registry");
    let stored = registry.find_account(&token_account).expect("the token account");
    assert_eq!(
        stored.credential_kind,
        Some(ah_credentials::CredentialKind::LongLivedIssuedToken)
    );
    assert_eq!(stored.browser_profile.as_deref(), Some(account));
    let all = text(&output);
    assert!(
        all.contains("Sealed into the vault"),
        "the token is sealed in the vault: {all}"
    );
    assert!(!all.contains(&token), "the token never reaches the output");

    // The intent is consumed, the profile's browser is gone, and the REST
    // route reports the step complete.
    assert_eq!(load_intent(&home.sidecars(), &request_id).unwrap(), None);
    assert!(
        profile.join("browsers/chromium/SingletonLock").symlink_metadata().is_err(),
        "the mint's browser released the profile"
    );
    assert!(
        !profile.join(".ah-browser.lock").exists(),
        "the run released the Agent Browser Profile lock"
    );
    assert_eq!(
        enrollment_status(&server, &request_id).await,
        (
            "complete".to_string(),
            vec![("setup_token".to_string(), "established".to_string())],
            false
        )
    );
}

/// The enrollment run takes the Agent Browser Profile lock (the one `ah
/// browser` and the forwarding-setup window take): a profile another live
/// process holds is refused with the holder named, before any browser starts,
/// the holder's lock is left alone and the intent is kept. While the command
/// runs it holds the lock itself (covered by the successful mint test, which
/// asserts the lock file is gone afterwards).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_enroll_command_refuses_a_profile_another_process_holds() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("enroll-command-profile-lock");
    let home = ClientHome::new();
    home.init_vault();
    let server = start_server(&home).await;
    let (_provider, base, origin, _mock) = spawn_mock_with_state(ServerConfig::default()).await;
    let account = "claude-main";
    let profile = home.profile(account);
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": profile.display().to_string(),
            "purpose": "mint_issued_token",
            "autonomy": "stored_factors",
            "enroll": [],
        }),
    )
    .await;
    sign_in_in_profile(&profile, &origin).await;
    complete_login(&server, &request_id).await;

    // A live process (a sleeping child) holds the profile.
    let mut holder = Command::new("sleep").arg("120").spawn().expect("spawn the holder");
    let info = ah_automation_sessions::read_process_info(holder.id())
        .expect("read the holder")
        .expect("the holder is alive");
    let lock_path = profile.join(".ah-browser.lock");
    let lock = serde_json::json!({
        "instance_id": "b-held-by-another-tool",
        "pid": holder.id(),
        "pid_start_time": info.start_time,
        "profile": account,
    });
    std::fs::write(&lock_path, lock.to_string()).expect("write the lock");

    let consent_url = format!("{origin}/consent/token");
    let browser = chromium().display().to_string();
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--browser",
                &browser,
                "--headless",
                "--consent-url",
                &consent_url,
                "--probe-url",
                &base,
            ],
            &mut log,
            &[],
        )
        .await;
    let _ = holder.kill();
    let _ = holder.wait();
    assert!(!output.status.success(), "a held profile is refused");
    let all = text(&output);
    assert!(
        all.contains("is in use") && all.contains("b-held-by-another-tool"),
        "the refusal names the holder: {all}"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&lock_path).unwrap())
            .unwrap(),
        lock,
        "the holder's lock is untouched"
    );
    assert!(
        load_intent(&home.sidecars(), &request_id).unwrap().is_some(),
        "the intent is kept"
    );
}

/// A mint the provider refuses seals nothing and keeps the token factor
/// pending for a retry: the REST status says `failed`, the intent stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_enroll_command_refused_mint_keeps_the_token_factor() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("enroll-command-refused-mint");
    let home = ClientHome::new();
    home.init_vault();
    let server = start_server(&home).await;
    let (provider, base, origin, _mock) = spawn_mock_with_state(ServerConfig::default()).await;
    provider.set_consent_script(ConsentScript {
        orgs: [(FIXTURE_EMAIL.to_string(), FIXTURE_ORG.to_string())].into(),
        variant: ConsentVariant::Refuse,
    });
    let account = "claude-main";
    let profile = home.profile(account);
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": profile.display().to_string(),
            "purpose": "mint_issued_token",
            "autonomy": "stored_factors",
            "enroll": [],
        }),
    )
    .await;
    sign_in_in_profile(&profile, &origin).await;
    complete_login(&server, &request_id).await;

    let consent_url = format!("{origin}/consent/token");
    let browser = chromium().display().to_string();
    let output = home
        .run(
            &[
                "credentials",
                "enroll",
                "--request",
                &request_id,
                "--browser",
                &browser,
                "--headless",
                "--consent-url",
                &consent_url,
                "--probe-url",
                &base,
            ],
            &mut log,
            &[],
        )
        .await;
    assert!(
        !output.status.success(),
        "a refused grant fails the command"
    );
    assert!(text(&output).contains("kept"), "{}", text(&output));
    assert!(load_intent(&home.sidecars(), &request_id).unwrap().is_some());
    let registry = load_registry(&home.credentials_config()).await;
    assert!(
        registry.map_or(true, |r| r.find_account("claude-main-token").is_none()),
        "no token account is created"
    );
    assert_eq!(
        enrollment_status(&server, &request_id).await,
        (
            "pending".to_string(),
            vec![("setup_token".to_string(), "failed".to_string())],
            true
        )
    );
}

/// Goal scenario 2, hermetically and end to end: the user enrolls sign-in
/// factors through the Add-account flow (REST request and completion), runs
/// `ah credentials enroll` for a passkey, a TOTP seed and a setup-token in a
/// real Chromium, and Agent Harbor then uses them.
///
/// * The WebUI's status route walks pending to complete, factor by factor.
/// * The provider accepts an assertion signed with the sealed passkey, and a
///   FRESH password sign-in whose TOTP step is answered from the sealed seed
///   obtains a session token.
/// * Both tokens (the minted setup-token and the fresh sign-in's session
///   token) are delivered to a real `ah agent start --account` launch, whose
///   agent calls the provider with the token it was launched with; the
///   provider recognizes each (by the organization it names for that exact
///   token).
///
/// Where it stops: the agent is a stand-in script, not Claude Code, and the
/// provider is the mock; `ah ask` has no supported redirect to a mock provider
/// (see `e2e_live_soft_credentials_m15.rs`), so the final hop to a real model
/// is the gated live suite. The library sign-in has no `ah` wrapper for this
/// password flow, so the test hands the captured session token to the
/// production store with `ah credentials mint --from-stdin`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_scenario_two_enrolled_factors_sign_in_and_reach_the_agent_launch() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("scenario-two-enroll-then-sign-in");
    let home = ClientHome::new();
    home.init_vault();
    let server = start_server(&home).await;
    let (provider, base, origin, _mock) = spawn_mock_with_state(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    provider.set_consent_script(ConsentScript {
        orgs: [(FIXTURE_EMAIL.to_string(), FIXTURE_ORG.to_string())].into(),
        variant: ConsentVariant::Normal,
    });
    let account = "claude-main";
    let profile = home.profile(account);

    // 1. Add account, with the whole "keep me signed in" grant.
    let request_id = create_login_request(
        &server,
        serde_json::json!({
            "provider": "claude",
            "profilePath": profile.display().to_string(),
            "purpose": "mint_issued_token",
            "autonomy": "stored_factors",
            "enroll": ["passkey", "totp"],
        }),
    )
    .await;
    assert_eq!(
        enrollment_status(&server, &request_id).await.1,
        vec![
            ("passkey".to_string(), "pending".to_string()),
            ("totp".to_string(), "pending".to_string()),
            ("setup_token".to_string(), "pending".to_string()),
        ]
    );
    sign_in_in_profile(&profile, &origin).await;
    complete_login(&server, &request_id).await;

    // 2. The enrollment step runs on the host with the profile and vault.
    let pages = write_pages(&home, &origin);
    let consent_url = format!("{origin}/consent/token");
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
                "--consent-url",
                &consent_url,
                "--probe-url",
                &base,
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
    let kinds: Vec<&str> = outcome["enrolled"]
        .as_array()
        .expect("enrolled")
        .iter()
        .filter_map(|f| f["factor"].as_str())
        .collect();
    assert_eq!(kinds, ["passkey", "totp", "issued_token"], "{outcome}");
    let credential_id = outcome["enrolled"][0]["credential_id_b64"]
        .as_str()
        .expect("credential id")
        .to_string();
    assert_eq!(
        enrollment_status(&server, &request_id).await,
        (
            "complete".to_string(),
            vec![
                ("passkey".to_string(), "established".to_string()),
                ("totp".to_string(), "established".to_string()),
                ("setup_token".to_string(), "established".to_string()),
            ],
            false
        )
    );

    // 3. The sealed factors work at the provider: the passkey...
    let store = VaultTwoFactorStore::new(home.credentials_config(), PASSPHRASE);
    assert_sealed_passkey_accepted(&base, &store, account, &credential_id).await;
    // ...and a fresh sign-in whose TOTP code comes from the sealed seed.
    let session = sign_in_with_sealed_totp(&base, &store, account).await;
    assert!(session.access_token.contains("mock-password-token-"));
    log.record("passkey assertion and fresh TOTP sign-in accepted by the RP");

    // 4a. The minted setup-token reaches the agent launch, and the provider
    //     recognizes that very token.
    let minted = registry_token(&home, "claude-main-token");
    let report = provider.consent_report();
    assert_eq!(
        report.issued_sha256[FIXTURE_EMAIL],
        vec![sha256_hex(&minted)]
    );
    let observed = launch_claude_agent(&home, "claude-main-token", &base).await;
    log.record(format!(
        "agent launched with the minted token: {observed:?}"
    ));
    assert!(
        observed.contains(&format!("token_sha256={}", sha256_hex(&minted))),
        "the agent was launched with the minted token: {observed:?}"
    );
    assert!(
        observed.iter().any(|l| l == "api_key=<empty>"),
        "the ambient API key does not outrank the token: {observed:?}"
    );
    assert!(
        observed
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&format!("anthropic-organization-id: {FIXTURE_ORG}"))),
        "the provider recognized the token the agent presented: {observed:?}"
    );
    assert_eq!(
        provider.consent_report().probes.get(FIXTURE_EMAIL),
        Some(&2),
        "the mint's probe and the agent's call"
    );

    // 4b. The FRESH sign-in's session token reaches the agent launch too.
    provider.set_inference_script(InferenceScript {
        by_credential: [(
            session.access_token.clone(),
            InferenceReply::ok(vec![(
                "anthropic-organization-id".to_string(),
                "org-fresh-signin".to_string(),
            )])
            .for_account("fresh-signin"),
        )]
        .into(),
        default_reply: None,
    });
    let mut mint = home.command(&[
        "credentials",
        "mint",
        "--provider",
        "claude",
        "--account",
        "fresh-signin",
        "--from-stdin",
    ]);
    mint.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let line = format!("{}\n", session.access_token);
    let stored = tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        let mut child = mint.spawn().expect("spawn ah credentials mint");
        child.stdin.take().expect("stdin").write_all(line.as_bytes()).expect("write");
        child.reliable_wait_with_output().expect("wait")
    })
    .await
    .expect("join");
    assert!(
        stored.status.success(),
        "store the session token: {}",
        text(&stored)
    );
    let observed = launch_claude_agent(&home, "fresh-signin", &base).await;
    log.record(format!(
        "agent launched with the session token: {observed:?}"
    ));
    assert!(
        observed.contains(&format!(
            "token_sha256={}",
            sha256_hex(&session.access_token)
        )),
        "{observed:?}"
    );
    assert!(
        observed
            .iter()
            .any(|l| l.eq_ignore_ascii_case("anthropic-organization-id: org-fresh-signin")),
        "the provider recognized the session token: {observed:?}"
    );
    assert_eq!(provider.inference_calls().get("fresh-signin"), Some(&1));
}
