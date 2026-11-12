// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M17 verification — post-login hard-credential **enrollment drivers**
//! (`specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5, "M17
//! implementation notes").
//!
//! Every test consumes an enrollment intent the way the completion path does:
//! the intent is written as the login request's sidecar
//! (`enrollment::persist_intent`, the writer the REST server uses) and
//! `complete_login_enrollment` loads it, runs the drivers and removes it only
//! when every requested credential was established. The relying party is the
//! hermetic `ah-cred-test-server`, spawned in-process on loopback; nothing
//! leaves the host and no real provider is contacted.
//!
//! The passkey and TOTP tests drive a **real Chromium** over CDP
//! (`cdp_enrollment::CdpBrowser`, the production driver): the mock's own
//! pages run `navigator.credentials.create()` answered by a CDP virtual
//! authenticator, and show the authenticator-app setup the driver reads the
//! seed from. The browser runs `--headless=new`: the virtual authenticator and
//! the pages behave the same without a window, and no person watches a test.
//! On Linux a missing Chromium fails these tests; elsewhere they report
//! `QUALIFIED` and return, as the other browser-arbiter tests do.
//!
//! # Fakes, and why each is justified
//!
//! * **The provider** is the mock relying party: a real provider account
//!   cannot be used hermetically. The mock verifies what a real RP verifies at
//!   registration (`clientDataJSON` type / challenge / origin, `rpIdHash`, the
//!   UP flag, the attested credential id, an ES256 SPKI key) and at sign-in
//!   (an ES256 assertion against the registered key; an RFC 6238 code against
//!   the seed its setup showed), so a credential that was not genuinely
//!   established is rejected. Real-provider acceptance is the gated M15 suite.
//! * **The developer** who would click "Add a passkey" and type the email and
//!   password is the driver itself (the page contract's `start` selector and
//!   a scripted sign-in): driving the window's input for a person would test
//!   an input-injection stack, not the enrollment drivers.
//! * **`MockRpRegistrar`** (the API-registration path of `MintAndRegister`)
//!   posts to the mock's test registration endpoint: it stands in for a
//!   provider that registers a public key over an API, which no shipped
//!   provider offers.
//! * **The setup-token mint** of `purpose: mint_issued_token` is the M2 login
//!   driver over the hermetic HTTP transport: the production mint is M20's
//!   (deferred; `test_enrollment_completion_mints_a_setup_token` is pending).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_authenticator::{AuthenticatorService, FactorChallenge, RecordingAuditSink, TrustLevel};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::cdp_enrollment::{
    BrowserWindow, CdpBrowser, CdpPasskeyCeremony, CdpTotpSetup, ChromiumLaunch,
    PasskeyEnrollmentPage, TotpSetupPage,
};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::enrollment::{
    EnrollFactor, EnrollPurpose, EnrolledFactor, EnrollmentInputs, EnrollmentIntent,
    LoginDriverMinter, MintAndRegister, PasskeyInputs, PasskeyRegistrar, PasskeyRegistration,
    complete_login_enrollment, load_intent, persist_intent,
};
use ah_credentials::login_driver::{
    CLAUDE_SETUP_TOKEN_ENV, DeferredChallengeHook, HttpLoginTransport, capture_setup_token,
    read_shared_setup_token,
};
use ah_credentials::test_utils::TestLog;
use ah_credentials::two_factor::{
    AuthenticatorChallengeHook, AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink,
    VaultTwoFactorStore, registry_with_vault_factor,
};
use ah_credentials::{Error, ExecutorId};
use async_trait::async_trait;
use zeroize::Zeroizing;

const RFC6238_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const OTHER_SEED_BASE32: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
const PASSPHRASE: &str = "fleet-vault-passphrase";
/// The invented sign-in identity of the mock account.
const FIXTURE_EMAIL: &str = "alice@mail.example.test";
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Spawn the mock relying party; returns its `127.0.0.1` base URL.
async fn spawn_mock(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let (local, handle) = serve(addr, state).await.expect("spawn mock provider");
    (format!("http://{local}"), handle)
}

/// The mock's origin as the browser must see it: Chromium refuses a bare IP
/// as a WebAuthn RP id, `localhost` is a valid one (and a secure context).
fn browser_origin(base: &str) -> String {
    base.replace("127.0.0.1", "localhost")
}

fn test_config(dir: &Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

fn inputs() -> EnrollmentInputs {
    EnrollmentInputs {
        passphrase: Zeroizing::new(PASSPHRASE.to_string()),
        ..Default::default()
    }
}

/// Record an intent as the REST server does when the login request is
/// created; returns its request id.
fn record_intent(
    dir: &Path,
    provider: &str,
    account_profile: &str,
    purpose: EnrollPurpose,
    autonomy: AutonomyLevel,
    enroll: Vec<EnrollFactor>,
) -> String {
    let request_id = uuid::Uuid::now_v7().to_string();
    persist_intent(
        dir,
        &EnrollmentIntent {
            request_id: request_id.clone(),
            provider: provider.to_string(),
            account: String::new(),
            profile_path: format!("/profiles.example.test/{account_profile}"),
            owner: "org-fixture".to_string(),
            purpose,
            autonomy,
            enroll,
        },
    )
    .expect("record the intent");
    request_id
}

/// A headless Chromium over a fresh profile, its stderr in the test's log
/// directory. `None` (after logging `QUALIFIED`) where no Chromium exists
/// and the platform does not require one.
fn launch_browser(log: &TestLog, profile: &Path) -> Option<Arc<CdpBrowser>> {
    let Some(executable) = ChromiumLaunch::find_executable() else {
        if cfg!(target_os = "linux") {
            panic!(
                "no Chromium found (AH_CHROMIUM_EXECUTABLE, PLAYWRIGHT_CHROMIUM_EXECUTABLE, PATH)"
            );
        }
        log.append("QUALIFIED: no Chromium on this host; the CDP enrollment driver did not run");
        return None;
    };
    let mut launch = ChromiumLaunch::new(&executable, profile, BrowserWindow::Headless);
    launch.stderr_log = Some(PathBuf::from(format!(
        "{}.chromium.log",
        log.path().display()
    )));
    // On macOS Chromium reads its Safe Storage key from the login Keychain
    // (`--password-store` selects a Linux backend only). A test must not
    // touch the developer's Keychain, and a locked one (an SSH or CI
    // session) leaves a headless browser answering no CDP command; the mock
    // keychain keeps this throw-away profile off it.
    if cfg!(target_os = "macos") {
        launch.extra_args.push("--use-mock-keychain".to_string());
    }
    log.append(format!("launch {}", executable.display()));
    Some(Arc::new(
        CdpBrowser::launch(&launch).expect("launch Chromium over CDP"),
    ))
}

/// Sign in to the mock account in `browser`, continuing to `next`.
async fn sign_in(browser: &Arc<CdpBrowser>, origin: &str, next: &str) {
    let browser = browser.clone();
    let url = format!("{origin}/account/signin?next={next}");
    tokio::task::spawn_blocking(move || {
        browser.navigate(&url)?;
        browser.wait_for_any(&["[data-testid=username]"], STEP_TIMEOUT)?;
        browser.fill("[data-testid=username]", FIXTURE_EMAIL)?;
        browser.fill("[data-testid=password]", "fixture-password")?;
        browser.click("[data-testid=submit]")
    })
    .await
    .expect("join")
    .expect("sign in to the mock account");
}

async fn close(browser: Arc<CdpBrowser>) {
    tokio::task::spawn_blocking(move || browser.close())
        .await
        .expect("join")
        .expect("close");
}

fn passkey_page(origin: &str) -> PasskeyEnrollmentPage {
    PasskeyEnrollmentPage {
        url: format!("{origin}/account/security/passkey"),
        start: Some("[data-testid=add-passkey]".to_string()),
        success: "[data-testid=passkey-added]".to_string(),
        failure: Some("[data-testid=passkey-error]".to_string()),
        timeout: STEP_TIMEOUT,
    }
}

async fn rp_enrollments(http: &reqwest::Client, base: &str) -> serde_json::Value {
    http.get(format!("{base}/api/account/enrollments"))
        .send()
        .await
        .expect("enrollments")
        .json()
        .await
        .expect("enrollments json")
}

/// Sign the mock's fresh challenge with the sealed passkey and submit the
/// assertion; returns the HTTP status and body.
async fn assert_with_sealed_passkey(
    http: &reqwest::Client,
    base: &str,
    config: &CredentialsConfig,
    account: &str,
    label: &str,
    credential_id_b64: &str,
) -> (reqwest::StatusCode, serde_json::Value) {
    let challenge: serde_json::Value = http
        .get(format!("{base}/webauthn/assert-challenge"))
        .query(&[("credential_id", credential_id_b64)])
        .send()
        .await
        .expect("challenge")
        .json()
        .await
        .expect("challenge json");
    let challenge_bytes = data_encoding::BASE64URL_NOPAD
        .decode(challenge["challenge"].as_str().expect("challenge str").as_bytes())
        .expect("decode challenge");
    let store = VaultTwoFactorStore::new(config.clone(), PASSPHRASE);
    let response = store
        .authenticator(account, label, Arc::new(RecordingAuditSink::new()))
        .satisfy(&FactorChallenge::webauthn(account, challenge_bytes))
        .await
        .expect("sign an assertion with the sealed key");
    let assertion: serde_json::Value =
        serde_json::from_str(&response.take_value().expect("assertion")).expect("assertion json");
    let reply = http
        .post(format!("{base}/webauthn/assert"))
        .json(&assertion)
        .send()
        .await
        .expect("assert");
    let status = reply.status();
    (status, reply.json().await.expect("assert json"))
}

// ---------------------------------------------------------------------------
// Passkey — CDP virtual authenticator at the provider origin
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_passkey_enrollment_seals_a_soft_token_credential() {
    let log = TestLog::new("test_passkey_enrollment_seals_a_soft_token_credential");
    let (base, _mock) = spawn_mock(ServerConfig::default()).await;
    let origin = browser_origin(&base);
    let http = reqwest::Client::new();
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let account = "chatgpt-main";
    let label = "passkey-1";

    let request_id = record_intent(
        &sidecars,
        "chatgpt",
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let Some(browser) = launch_browser(&log, &tmp.path().join("profile")) else {
        return;
    };
    sign_in(&browser, &origin, "/account/security/passkey").await;
    log.append("signed in; running the passkey ceremony");

    let mut inputs = inputs();
    inputs.passkey = Some(PasskeyInputs {
        label: label.to_string(),
        rp_id: "localhost".to_string(),
        origin: origin.clone(),
    });
    inputs.passkey_ceremony = Some(Arc::new(CdpPasskeyCeremony::new(
        browser.clone(),
        passkey_page(&origin),
    )));
    let outcome = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect("the passkey enrollment completes");
    close(browser).await;
    log.append(format!("outcome: {} factor(s)", outcome.enrolled.len()));

    let [
        EnrolledFactor::Passkey {
            credential_id_b64,
            public_key_sec1_b64,
            sealed_path,
            ..
        },
    ] = outcome.enrolled.as_slice()
    else {
        panic!("expected exactly one passkey, got {:?}", outcome.enrolled);
    };
    assert_eq!(
        outcome.account, account,
        "the account comes from the intent's profile"
    );

    // The intent is consumed only because a credential was sealed.
    assert_eq!(
        load_intent(&sidecars, &request_id).unwrap(),
        None,
        "intent consumed"
    );
    let factors = VaultTwoFactorStore::new(config.clone(), PASSPHRASE)
        .list(account)
        .await
        .expect("list factors");
    assert!(
        factors.iter().any(|f| f.kind == "passkey"
            && f.credential_id.as_deref() == Some(credential_id_b64.as_str())
            && f.public_key_sec1.as_deref() == Some(public_key_sec1_b64.as_str())
            && f.origin.as_deref() == Some(origin.as_str())),
        "the passkey is sealed in the vault store: {factors:?}"
    );
    let sealed = std::fs::read(sealed_path).expect("read the sealed passkey");
    assert!(
        !String::from_utf8_lossy(&sealed).contains("private_key_pkcs8"),
        "the sealed object is ciphertext"
    );

    // The provider registered the credential the browser created...
    let rp = rp_enrollments(&http, &base).await;
    assert_eq!(
        rp["passkeys"],
        serde_json::json!([credential_id_b64]),
        "the RP registered exactly the enrolled credential"
    );
    // ...and the SEALED private key is that credential's: the RP verifies an
    // assertion it signs against the public key the browser registered.
    let (status, body) =
        assert_with_sealed_passkey(&http, &base, &config, account, label, credential_id_b64).await;
    assert!(
        status.is_success() && body["ok"] == true,
        "the RP accepts an assertion from the sealed passkey: {status} {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_passkey_enrollment_refused_by_the_provider_seals_nothing() {
    let log = TestLog::new("test_passkey_enrollment_refused_by_the_provider_seals_nothing");
    // An attestation-enforcing provider refuses the non-attested credential.
    let (base, _mock) = spawn_mock(ServerConfig {
        attestation_required: true,
        ..Default::default()
    })
    .await;
    let origin = browser_origin(&base);
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let account = "chatgpt-main";

    let request_id = record_intent(
        &sidecars,
        "chatgpt",
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let Some(browser) = launch_browser(&log, &tmp.path().join("profile")) else {
        return;
    };
    sign_in(&browser, &origin, "/account/security/passkey").await;
    let mut inputs = inputs();
    inputs.passkey = Some(PasskeyInputs {
        label: "passkey-1".to_string(),
        rp_id: "localhost".to_string(),
        origin: origin.clone(),
    });
    inputs.passkey_ceremony = Some(Arc::new(CdpPasskeyCeremony::new(
        browser.clone(),
        passkey_page(&origin),
    )));
    let error = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect_err("a refused passkey fails the enrollment");
    close(browser).await;
    log.append(format!("refused as expected: {error}"));
    assert!(matches!(error, Error::LoginFlow(_)), "got {error}");

    // Recorded but not established: the intent stays, nothing is sealed.
    assert!(
        load_intent(&sidecars, &request_id).unwrap().is_some(),
        "intent kept for a retry"
    );
    assert!(
        VaultTwoFactorStore::new(config, PASSPHRASE)
            .list(account)
            .await
            .unwrap()
            .is_empty(),
        "no credential is sealed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_passkey_ceremony_refuses_a_page_off_the_provider_origin() {
    let log = TestLog::new("test_passkey_ceremony_refuses_a_page_off_the_provider_origin");
    let (base, _mock) = spawn_mock(ServerConfig::default()).await;
    let origin = browser_origin(&base);
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let request_id = record_intent(
        &sidecars,
        "chatgpt",
        "chatgpt-main",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let Some(browser) = launch_browser(&log, &tmp.path().join("profile")) else {
        return;
    };
    sign_in(&browser, &origin, "/account/security/passkey").await;
    let mut inputs = inputs();
    // The intent's provider origin is not where the page is served.
    inputs.passkey = Some(PasskeyInputs {
        label: "passkey-1".to_string(),
        rp_id: "localhost".to_string(),
        origin: "http://localhost:1".to_string(),
    });
    inputs.passkey_ceremony = Some(Arc::new(CdpPasskeyCeremony::new(
        browser.clone(),
        passkey_page(&origin),
    )));
    let error = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect_err("a ceremony off the provider origin is refused");
    close(browser).await;
    assert!(
        error.to_string().contains("not the provider origin"),
        "got {error}"
    );
    assert!(load_intent(&sidecars, &request_id).unwrap().is_some());
}

/// A loopback HTTP responder that answers every request with a `302` to
/// `target`: a provider-origin page that redirects the browser elsewhere.
async fn spawn_redirector(target: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let target = target.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    format!("http://localhost:{port}")
}

/// The configured page is at the provider origin, but the provider (or
/// something between) redirects the browser to another origin that also
/// runs a passkey page: no virtual authenticator is offered there and
/// nothing is created or sealed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_passkey_ceremony_refuses_a_redirect_off_the_provider_origin() {
    let log = TestLog::new("test_passkey_ceremony_refuses_a_redirect_off_the_provider_origin");
    let (base, _mock) = spawn_mock(ServerConfig::default()).await;
    let elsewhere = browser_origin(&base);
    let http = reqwest::Client::new();
    // The "provider" origin redirects its passkey page to the other origin.
    let provider = spawn_redirector(format!("{elsewhere}/account/security/passkey")).await;
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let request_id = record_intent(
        &sidecars,
        "chatgpt",
        "chatgpt-main",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let Some(browser) = launch_browser(&log, &tmp.path().join("profile")) else {
        return;
    };
    // Signed in at the other origin, so its passkey page would run.
    sign_in(&browser, &elsewhere, "/account/security/passkey").await;
    let mut inputs = inputs();
    inputs.passkey = Some(PasskeyInputs {
        label: "passkey-1".to_string(),
        rp_id: "localhost".to_string(),
        origin: provider.clone(),
    });
    inputs.passkey_ceremony = Some(Arc::new(CdpPasskeyCeremony::new(
        browser.clone(),
        passkey_page(&provider),
    )));
    let error = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect_err("a ceremony redirected off the provider origin is refused");
    close(browser).await;
    log.append(format!("refused as expected: {error}"));
    assert!(
        error
            .to_string()
            .contains(&format!("is at {elsewhere}, not the provider origin")),
        "the landed page was refused: {error}"
    );
    assert_eq!(
        rp_enrollments(&http, &base).await["passkeys"],
        serde_json::json!([]),
        "no credential was created at the other origin"
    );
    assert!(
        VaultTwoFactorStore::new(config, PASSPHRASE)
            .list("chatgpt-main")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(load_intent(&sidecars, &request_id).unwrap().is_some());
}

// ---------------------------------------------------------------------------
// TOTP — seed captured from the authenticator setup during sign-in
// ---------------------------------------------------------------------------

fn totp_setup_page(origin: &str) -> TotpSetupPage {
    TotpSetupPage {
        origin: origin.to_string(),
        // The sign-in lands on the setup step itself.
        url: None,
        otpauth_uri: Some("[data-testid=totp-setup-uri]".to_string()),
        setup_key: Some("[data-testid=totp-setup-key]".to_string()),
        code_input: "[data-testid=totp-setup-code]".to_string(),
        submit: "[data-testid=totp-setup-submit]".to_string(),
        success: "[data-testid=totp-setup-done]".to_string(),
        failure: Some("[data-testid=totp-setup-error]".to_string()),
        timeout: STEP_TIMEOUT,
    }
}

/// Sign in over the M2 HTTP login driver to the mock's 2FA-requiring
/// password flow, solving its TOTP step from `account`'s sealed factor.
async fn sign_in_with_sealed_totp(
    base: &str,
    config: &CredentialsConfig,
    account: &str,
    label: &str,
) -> ah_credentials::Result<ah_credentials::login_driver::CapturedCredential> {
    let store = VaultTwoFactorStore::new(config.clone(), PASSPHRASE);
    let registry = registry_with_vault_factor(
        store.authenticator(account, label, Arc::new(RecordingAuditSink::new())),
        TrustLevel::StoredSecret,
    );
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, account, &policy, &requests);
    capture_setup_token(&HttpLoginTransport::new().expect("transport"), base, &hook).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_totp_seed_captured_during_sign_in_is_stored() {
    let log = TestLog::new("test_totp_seed_captured_during_sign_in_is_stored");
    // The password sign-in demands a TOTP step once the account has one.
    let (base, _mock) = spawn_mock(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    let origin = browser_origin(&base);
    let http = reqwest::Client::new();
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let account = "cursor-main";

    let request_id = record_intent(
        &sidecars,
        "cursor",
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let Some(browser) = launch_browser(&log, &tmp.path().join("profile")) else {
        return;
    };
    // The sign-in continues into "set up an authenticator app".
    sign_in(&browser, &origin, "/account/security/totp/setup").await;
    log.append("signed in; capturing the authenticator seed");

    let audit = Arc::new(RecordingAuditSink::new());
    let mut inputs = inputs();
    inputs.totp_setup = Some(Arc::new(CdpTotpSetup::new(
        browser.clone(),
        totp_setup_page(&origin),
    )));
    inputs.audit = Some(audit.clone());
    let outcome = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect("the TOTP enrollment completes");
    close(browser).await;

    let [
        EnrolledFactor::Totp {
            label,
            sealed_path,
            confirmed,
        },
    ] = outcome.enrolled.as_slice()
    else {
        panic!(
            "expected exactly one TOTP factor, got {:?}",
            outcome.enrolled
        );
    };
    assert!(*confirmed, "the provider confirmed the captured seed");
    assert_eq!(
        audit.len(),
        1,
        "the confirmation code was derived from the sealed seed"
    );
    assert_eq!(
        load_intent(&sidecars, &request_id).unwrap(),
        None,
        "intent consumed"
    );
    let sealed = std::fs::read(sealed_path).expect("read the sealed seed");
    assert!(
        !String::from_utf8_lossy(&sealed).contains("seed_base32"),
        "the seed is sealed ciphertext"
    );
    let rp = rp_enrollments(&http, &base).await;
    assert_eq!(rp["totp_active"], true, "the provider turned TOTP on: {rp}");
    assert_eq!(rp["totp_setups_completed"], 1);

    // A later sign-in: the RP's TOTP step accepts a code generated from the
    // stored seed...
    let captured = sign_in_with_sealed_totp(&base, &config, account, label)
        .await
        .expect("a code from the stored seed passes the RP's TOTP step");
    assert!(captured.access_token.contains("mock-password-token-"));
    // ...and rejects one from any other seed (the RP genuinely verifies).
    let other = tempfile::tempdir().unwrap();
    let other_config = test_config(other.path());
    VaultTwoFactorStore::new(other_config.clone(), PASSPHRASE)
        .enroll_totp(account, "totp", OTHER_SEED_BASE32)
        .await
        .unwrap();
    let error = sign_in_with_sealed_totp(&base, &other_config, account, "totp")
        .await
        .expect_err("a code from another seed is refused");
    assert!(matches!(error, Error::LoginFlow(_)), "got {error}");
}

/// An authenticator setup shown at another origin than the provider's is
/// not read: nothing is sealed and the RP turns nothing on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_totp_setup_off_the_provider_origin_is_not_read() {
    let log = TestLog::new("test_totp_setup_off_the_provider_origin_is_not_read");
    let (base, _mock) = spawn_mock(ServerConfig::default()).await;
    let origin = browser_origin(&base);
    let http = reqwest::Client::new();
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let request_id = record_intent(
        &sidecars,
        "cursor",
        "cursor-main",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let Some(browser) = launch_browser(&log, &tmp.path().join("profile")) else {
        return;
    };
    sign_in(&browser, &origin, "/account/security/totp/setup").await;
    let mut inputs = inputs();
    // The provider is somewhere else than the page the sign-in landed on.
    inputs.totp_setup = Some(Arc::new(CdpTotpSetup::new(
        browser.clone(),
        totp_setup_page("http://localhost:1"),
    )));
    let error = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect_err("a setup off the provider origin is refused");
    close(browser).await;
    assert!(
        error.to_string().contains("not the provider origin"),
        "got {error}"
    );
    assert!(
        VaultTwoFactorStore::new(config, PASSPHRASE)
            .list("cursor-main")
            .await
            .unwrap()
            .is_empty(),
        "no seed is sealed"
    );
    assert_eq!(
        rp_enrollments(&http, &base).await["totp_setups_completed"],
        0
    );
    assert!(load_intent(&sidecars, &request_id).unwrap().is_some());
}

/// A setup step whose confirmation the provider refuses leaves no sealed
/// seed behind (and keeps the intent).
struct RefusingSetup;

#[async_trait]
impl ah_credentials::TotpSetupCeremony for RefusingSetup {
    async fn read_seed(&self) -> ah_credentials::Result<Zeroizing<String>> {
        Ok(Zeroizing::new(RFC6238_BASE32.to_string()))
    }

    async fn confirm(&self, _code: &str) -> ah_credentials::Result<()> {
        Err(Error::LoginFlow(
            "the provider refused the code".to_string(),
        ))
    }
}

#[tokio::test]
async fn test_totp_setup_refused_at_confirmation_unseals_the_seed() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let request_id = record_intent(
        &sidecars,
        "cursor",
        "cursor-main",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let mut inputs = inputs();
    inputs.totp_setup = Some(Arc::new(RefusingSetup));
    complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect_err("a refused confirmation fails the enrollment");
    assert!(
        VaultTwoFactorStore::new(config, PASSPHRASE)
            .list("cursor-main")
            .await
            .unwrap()
            .is_empty(),
        "the sealed seed was removed again"
    );
    assert!(load_intent(&sidecars, &request_id).unwrap().is_some());
}

#[tokio::test]
async fn test_totp_pasted_setup_key_is_sealed_unconfirmed() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let request_id = record_intent(
        &sidecars,
        "grok",
        "grok-main",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let mut inputs = inputs();
    inputs.totp_seed_base32 = Some(Zeroizing::new(RFC6238_BASE32.to_string()));
    let outcome = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect("a pasted key is sealed");
    assert!(matches!(
        outcome.enrolled.as_slice(),
        [EnrolledFactor::Totp {
            confirmed: false,
            ..
        }]
    ));
}

// ---------------------------------------------------------------------------
// Missing inputs are hard errors that keep the intent
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_enrollment_with_a_missing_driver_input_keeps_the_intent() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    for (enroll, purpose) in [
        (vec![EnrollFactor::Totp], EnrollPurpose::PersistentAccount),
        (
            vec![EnrollFactor::Passkey],
            EnrollPurpose::PersistentAccount,
        ),
        (
            vec![EnrollFactor::EmailChannel],
            EnrollPurpose::PersistentAccount,
        ),
        (vec![], EnrollPurpose::MintIssuedToken),
    ] {
        let request_id = record_intent(
            &sidecars,
            "claude",
            "claude-main",
            purpose,
            AutonomyLevel::PlusEmail,
            enroll.clone(),
        );
        let error = complete_login_enrollment(&config, &sidecars, &request_id, &inputs())
            .await
            .expect_err("a missing driver input must fail");
        assert!(
            matches!(error, Error::Validation(_)),
            "{enroll:?}: got {error}"
        );
        assert!(load_intent(&sidecars, &request_id).unwrap().is_some());
    }
}

#[tokio::test]
async fn test_completion_without_a_recorded_intent_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let error = complete_login_enrollment(&config, tmp.path(), "no-such-request", &inputs())
        .await
        .expect_err("nothing to consume");
    assert!(matches!(error, Error::Validation(_)), "got {error}");
}

// ---------------------------------------------------------------------------
// API-registration passkey path (MintAndRegister) and the M20 mint seam
// ---------------------------------------------------------------------------

/// A provider that registers a public key over an API: here the mock's test
/// registration endpoint (see the module header).
struct MockRpRegistrar {
    base: String,
    client: reqwest::Client,
}

#[async_trait]
impl PasskeyRegistrar for MockRpRegistrar {
    async fn register(&self, reg: PasskeyRegistration<'_>) -> ah_credentials::Result<()> {
        let resp = self
            .client
            .post(format!("{}/api/webauthn/register", self.base))
            .json(&serde_json::json!({
                "credential_id": reg.credential_id_b64,
                "public_key_sec1": reg.public_key_sec1_b64,
                "rp_id": reg.rp_id,
                "origin": reg.origin,
            }))
            .send()
            .await
            .map_err(|e| Error::LoginFlow(format!("register failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(Error::LoginFlow(format!(
                "mock RP rejected registration: {}",
                resp.status()
            )));
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_api_registered_passkey_is_sealed_and_verifies() {
    let (base, _mock) = spawn_mock(ServerConfig::default()).await;
    let http = reqwest::Client::new();
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let account = "chatgpt-main";
    let request_id = record_intent(
        &sidecars,
        "chatgpt",
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let mut inputs = inputs();
    inputs.passkey = Some(PasskeyInputs {
        label: "passkey-api".to_string(),
        rp_id: "ah-cred-mock".to_string(),
        origin: "https://ah-cred-mock".to_string(),
    });
    inputs.passkey_ceremony = Some(Arc::new(MintAndRegister::new(MockRpRegistrar {
        base: base.clone(),
        client: http.clone(),
    })));
    let outcome = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect("API-registered passkey enrollment");
    let [
        EnrolledFactor::Passkey {
            credential_id_b64, ..
        },
    ] = outcome.enrolled.as_slice()
    else {
        panic!("expected a passkey, got {:?}", outcome.enrolled);
    };
    let (status, body) = assert_with_sealed_passkey(
        &http,
        &base,
        &config,
        account,
        "passkey-api",
        credential_id_b64,
    )
    .await;
    assert!(status.is_success() && body["ok"] == true, "{status} {body}");
}

/// The `mint_issued_token` purpose runs whatever `SetupTokenMinter` the
/// caller supplies — the seam M20's production mint plugs into. Here the M2
/// login driver over the hermetic transport stands in for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_mint_issued_token_purpose_runs_the_minter_seam() {
    let (base, _mock) = spawn_mock(ServerConfig {
        drift: true,
        ..Default::default()
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let account = "claude-main";
    let request_id = record_intent(
        &sidecars,
        "claude",
        account,
        EnrollPurpose::MintIssuedToken,
        AutonomyLevel::StoredFactors,
        vec![],
    );
    let mut inputs = inputs();
    inputs.token_minter = Some(Arc::new(LoginDriverMinter::new(
        HttpLoginTransport::new().expect("transport"),
        base.clone(),
        DeferredChallengeHook,
    )));
    let outcome = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect("mint issued token");
    assert!(matches!(
        outcome.enrolled.as_slice(),
        [EnrolledFactor::IssuedToken {
            mint_count: Some(_),
            ..
        }]
    ));
    let exec = ExecutorId::new("executor-b").unwrap();
    let stored = read_shared_setup_token(&config, account, Some(&exec), PASSPHRASE)
        .await
        .expect("second executor decrypts the stored setup-token");
    assert!(
        stored[CLAUDE_SETUP_TOKEN_ENV]
            .as_str()
            .unwrap_or_default()
            .contains("mock-password-token-")
    );
}

// ---------------------------------------------------------------------------
// Partial progress and retries
// ---------------------------------------------------------------------------

/// A driver that fails after another succeeded keeps the intent with only
/// the factors still missing, so the retry establishes those and does not
/// repeat the ones the provider already has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_failed_enrollment_keeps_only_the_missing_factors_for_the_retry() {
    let (base, _mock) = spawn_mock(ServerConfig::default()).await;
    let http = reqwest::Client::new();
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let account = "grok-main";
    let request_id = record_intent(
        &sidecars,
        "grok",
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp, EnrollFactor::Passkey],
    );
    let passkey = PasskeyInputs {
        label: "passkey-api".to_string(),
        rp_id: "ah-cred-mock".to_string(),
        origin: "https://ah-cred-mock".to_string(),
    };

    // 1. The TOTP key is sealed; the passkey registration cannot reach the
    //    provider (nothing listens on the registrar's address).
    let unreachable = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = format!("http://{}", unreachable.local_addr().unwrap());
    drop(unreachable);
    let mut first = inputs();
    first.totp_seed_base32 = Some(Zeroizing::new(RFC6238_BASE32.to_string()));
    first.passkey = Some(passkey.clone());
    first.passkey_ceremony = Some(Arc::new(MintAndRegister::new(MockRpRegistrar {
        base: dead,
        client: http.clone(),
    })));
    complete_login_enrollment(&config, &sidecars, &request_id, &first)
        .await
        .expect_err("the passkey registration fails");
    let kept = load_intent(&sidecars, &request_id)
        .unwrap()
        .expect("the intent is kept for the retry");
    assert_eq!(
        kept.enroll,
        vec![EnrollFactor::Passkey],
        "only the passkey is missing"
    );
    let store = VaultTwoFactorStore::new(config.clone(), PASSPHRASE);
    assert_eq!(
        store.list(account).await.unwrap().len(),
        1,
        "the TOTP seed is sealed"
    );

    // 2. The retry has no TOTP input at all: the TOTP factor is done.
    let mut retry = inputs();
    retry.passkey = Some(passkey);
    retry.passkey_ceremony = Some(Arc::new(MintAndRegister::new(MockRpRegistrar {
        base: base.clone(),
        client: http.clone(),
    })));
    let outcome = complete_login_enrollment(&config, &sidecars, &request_id, &retry)
        .await
        .expect("the retry establishes the passkey");
    assert!(matches!(
        outcome.enrolled.as_slice(),
        [EnrolledFactor::Passkey { .. }]
    ));
    assert_eq!(
        load_intent(&sidecars, &request_id).unwrap(),
        None,
        "intent consumed"
    );
    let kinds: Vec<String> =
        store.list(account).await.unwrap().into_iter().map(|f| f.kind).collect();
    assert_eq!(kinds.len(), 2, "one TOTP seed and one passkey: {kinds:?}");
}

/// Enrolling over an existing factor label is refused before any ceremony:
/// the factor the provider may still have active is not replaced.
#[tokio::test]
async fn test_enrollment_over_an_existing_factor_label_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(&tmp.path().join("credentials"));
    let sidecars = tmp.path().join("login-surfaces");
    let store = VaultTwoFactorStore::new(config.clone(), PASSPHRASE);
    store.enroll_totp("cursor-main", "totp", OTHER_SEED_BASE32).await.unwrap();
    let request_id = record_intent(
        &sidecars,
        "cursor",
        "cursor-main",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let mut inputs = inputs();
    inputs.totp_setup = Some(Arc::new(RefusingSetup));
    let error = complete_login_enrollment(&config, &sidecars, &request_id, &inputs)
        .await
        .expect_err("an existing label is refused");
    assert!(matches!(error, Error::Validation(_)), "got {error}");
    // The existing seed survives: a refused setup did not remove it.
    let factors = store.list("cursor-main").await.unwrap();
    assert_eq!(factors.len(), 1);
    assert!(load_intent(&sidecars, &request_id).unwrap().is_some());
}
