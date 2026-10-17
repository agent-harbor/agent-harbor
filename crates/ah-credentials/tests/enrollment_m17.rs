// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M17 verification — post-login hard-credential **enrollment drivers**.
//!
//! Every test here is HERMETIC against the M0 mock provider
//! (`ah-cred-test-server`, spawned in-process on loopback): no network, no real
//! provider. Each enrollment driver is exercised end to end and its established
//! credential verified against the mock as a genuine relying party / transport:
//!
//! * TOTP — a sealed seed solves a TOTP challenge the mock's `verify_totp`
//!   accepts (and a mismatched seed is rejected).
//! * passkey — a minted + sealed soft-passkey, registered through the
//!   [`PasskeyRegistrar`] seam against the mock `WebAuthnRp`, produces an ES256
//!   assertion the mock verifies (and a tampered one is rejected).
//! * email channel — a scoped [`InboundAddress`] is minted in the deployment's
//!   address model and parses back to the user's slug and login token.
//! * mint_issued_token — a setup-token is minted + stored via the
//!   [`SetupTokenMinter`] seam over the hermetic `HttpLoginTransport`.
//!
//! The only LIVE-GATED legs are the real browser `navigator.credentials.create`
//! ceremony (behind [`PasskeyRegistrar`], here the mock RP HTTP register) and the
//! real provider setup-token mint (behind [`SetupTokenMinter`], here the mock
//! transport).

use std::net::SocketAddr;
use std::sync::Arc;

use ah_authenticator::{AuthenticatorService, FactorChallenge, RecordingAuditSink};
use ah_cred_test_server::webauthn_rp::verify_totp;
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::enrollment::{
    EnrollFactor, EnrollPurpose, EnrolledFactor, EnrollmentInputs, EnrollmentIntent,
    LoginDriverMinter, PasskeyInputs, PasskeyRegistrar, PasskeyRegistration, perform_enrollment,
};
use ah_credentials::inbound_address::{AddressTemplate, UserSlug};
use ah_credentials::login_driver::{
    CLAUDE_SETUP_TOKEN_ENV, DeferredChallengeHook, HttpLoginTransport, read_shared_setup_token,
};
use ah_credentials::two_factor::{AutonomyLevel, VaultTwoFactorStore};
use ah_credentials::{Error, ExecutorId};
use async_trait::async_trait;

const RFC6238_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const OTHER_SEED_BASE32: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
/// The inbound mail domain used by the email-channel tests (reserved `.test`
/// TLD, RFC 2606).
const TEST_MAIL_DOMAIN: &str = "mail.agent-harbor.test";

async fn spawn_mock(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let (local, handle) = serve(addr, state).await.expect("spawn mock provider");
    (format!("http://{local}"), handle)
}

fn test_config(dir: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

fn base_inputs(passphrase: &str) -> EnrollmentInputs {
    EnrollmentInputs {
        passphrase: passphrase.to_string(),
        ..Default::default()
    }
}

fn intent(
    account: &str,
    purpose: EnrollPurpose,
    autonomy: AutonomyLevel,
    enroll: Vec<EnrollFactor>,
) -> EnrollmentIntent {
    EnrollmentIntent {
        request_id: format!("req-{}", uuid::Uuid::now_v7()),
        provider: "claude".to_string(),
        account: account.to_string(),
        purpose,
        autonomy,
        enroll,
    }
}

// ---------------------------------------------------------------------------
// TOTP driver — a sealed seed solves a code the mock genuinely verifies.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enroll_totp_seals_seed_that_solves_against_mock() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";

    let intent = intent(
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let mut inputs = base_inputs(passphrase);
    inputs.totp_seed_base32 = Some(RFC6238_BASE32.to_string());

    let outcome = perform_enrollment(&config, &intent, &inputs).await.expect("totp enrollment");
    assert_eq!(outcome.enrolled.len(), 1);
    let (label, sealed_path) = match &outcome.enrolled[0] {
        EnrolledFactor::Totp { label, sealed_path } => (label.clone(), sealed_path.clone()),
        other => panic!("expected a totp factor, got {other:?}"),
    };
    assert_eq!(label, "totp");

    // Sealed at rest: the seed is never cleartext.
    let raw = std::fs::read(&sealed_path).expect("read sealed seed");
    assert!(
        !String::from_utf8_lossy(&raw).contains(RFC6238_BASE32),
        "the TOTP seed must not be stored in cleartext"
    );

    // Round-trip: the sealed seed produces a code the mock's RFC 6238 verifier
    // accepts as derived from the ACTUAL enrolled seed.
    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    let audit = Arc::new(RecordingAuditSink::new());
    let auth = store.authenticator(account, &label, audit.clone());
    let response = auth
        .satisfy(&FactorChallenge::totp(account))
        .await
        .expect("solve TOTP from sealed seed");
    let code = response.take_value().expect("code");
    let now = chrono::Utc::now().timestamp();
    assert!(
        verify_totp(RFC6238_BASE32, &code, now),
        "the mock relying party accepts a code from the enrolled seed"
    );
    assert_eq!(audit.len(), 1, "one 2FA-secret decryption audit event");
    // Negative: the code is NOT valid against a different seed.
    assert!(
        !verify_totp(OTHER_SEED_BASE32, &code, now),
        "a code from the enrolled seed must not verify against a different seed"
    );
}

#[tokio::test]
async fn enroll_totp_without_seed_is_a_hard_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let intent = intent(
        "acct",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Totp],
    );
    let inputs = base_inputs("pass");
    let err = perform_enrollment(&config, &intent, &inputs)
        .await
        .expect_err("missing seed must fail");
    assert!(matches!(err, Error::Validation(_)), "got {err}");
}

// ---------------------------------------------------------------------------
// Passkey driver — mint + seal + register, verified against the mock WebAuthnRp.
// ---------------------------------------------------------------------------

/// The live browser-registration seam, implemented here against the mock RP's
/// HTTP register endpoint (the production impl drives a CDP virtual authenticator).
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
async fn enroll_passkey_mints_seals_and_registers_verifiable_against_mock() {
    let (base, _handle) = spawn_mock(ServerConfig::default()).await;
    let http = reqwest::Client::new();

    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";
    let rp_id = "ah-cred-mock";
    let origin = "https://ah-cred-mock";
    let label = "passkey-1";

    let intent = intent(
        account,
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let mut inputs = base_inputs(passphrase);
    inputs.passkey = Some(PasskeyInputs {
        label: label.to_string(),
        rp_id: rp_id.to_string(),
        origin: origin.to_string(),
        credential_id: b"m17-enroll-passkey".to_vec(),
    });
    inputs.passkey_registrar = Some(Arc::new(MockRpRegistrar {
        base: base.clone(),
        client: http.clone(),
    }));

    let outcome = perform_enrollment(&config, &intent, &inputs).await.expect("passkey enrollment");
    let (credential_id_b64, sealed_path) = match &outcome.enrolled[0] {
        EnrolledFactor::Passkey {
            credential_id_b64,
            sealed_path,
            ..
        } => (credential_id_b64.clone(), sealed_path.clone()),
        other => panic!("expected a passkey factor, got {other:?}"),
    };

    // Sealed at rest: the private key never touches disk in cleartext.
    let raw = std::fs::read(&sealed_path).expect("read sealed passkey");
    assert!(
        !String::from_utf8_lossy(&raw).contains("private_key_pkcs8")
            || !String::from_utf8_lossy(&raw).contains("BEGIN"),
        "the passkey private key is sealed ciphertext"
    );

    // The registration is genuine: the mock RP issues a fresh challenge, the
    // vault-sealed credential signs it, and the mock verifies the ES256 assertion.
    let challenge: serde_json::Value = http
        .get(format!("{base}/webauthn/assert-challenge"))
        .query(&[("credential_id", credential_id_b64.as_str())])
        .send()
        .await
        .expect("challenge")
        .json()
        .await
        .expect("challenge json");
    let challenge_bytes = data_encoding::BASE64URL_NOPAD
        .decode(challenge["challenge"].as_str().expect("challenge str").as_bytes())
        .expect("decode challenge");

    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    let audit = Arc::new(RecordingAuditSink::new());
    let auth = store.authenticator(account, label, audit);
    let response = auth
        .satisfy(&FactorChallenge::webauthn(account, challenge_bytes))
        .await
        .expect("sign assertion from sealed key");
    let assertion: serde_json::Value =
        serde_json::from_str(&response.take_value().expect("assertion")).expect("assertion json");

    let assert_resp = http
        .post(format!("{base}/webauthn/assert"))
        .json(&assertion)
        .send()
        .await
        .expect("assert");
    let status = assert_resp.status();
    let body: serde_json::Value = assert_resp.json().await.expect("assert json");
    assert!(
        status.is_success() && body["ok"] == true,
        "the mock verified the enrolled passkey's assertion: {body}"
    );

    // Negative: a tampered signature is rejected by the genuine relying party.
    let challenge2: serde_json::Value = http
        .get(format!("{base}/webauthn/assert-challenge"))
        .query(&[("credential_id", credential_id_b64.as_str())])
        .send()
        .await
        .expect("challenge2")
        .json()
        .await
        .expect("challenge2 json");
    let cb2 = data_encoding::BASE64URL_NOPAD
        .decode(challenge2["challenge"].as_str().unwrap().as_bytes())
        .unwrap();
    let store2 = VaultTwoFactorStore::new(config.clone(), passphrase);
    let resp2 = store2
        .authenticator(account, label, Arc::new(RecordingAuditSink::new()))
        .satisfy(&FactorChallenge::webauthn(account, cb2))
        .await
        .expect("assertion 2");
    let mut tampered: serde_json::Value =
        serde_json::from_str(&resp2.take_value().unwrap()).unwrap();
    tampered["signature"] = serde_json::Value::String("AAAA".to_string());
    let bad = http
        .post(format!("{base}/webauthn/assert"))
        .json(&tampered)
        .send()
        .await
        .expect("assert tampered");
    assert_eq!(
        bad.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "a tampered assertion must be rejected"
    );
}

#[tokio::test]
async fn enroll_passkey_without_registrar_is_a_hard_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let intent = intent(
        "acct",
        EnrollPurpose::PersistentAccount,
        AutonomyLevel::StoredFactors,
        vec![EnrollFactor::Passkey],
    );
    let mut inputs = base_inputs("pass");
    inputs.passkey = Some(PasskeyInputs {
        label: "p".to_string(),
        rp_id: "rp".to_string(),
        origin: "https://rp".to_string(),
        credential_id: vec![],
    });
    let err = perform_enrollment(&config, &intent, &inputs)
        .await
        .expect_err("missing registrar seam must fail");
    assert!(matches!(err, Error::Validation(_)), "got {err}");
}

// ---------------------------------------------------------------------------
// Email-channel driver — a scoped InboundAddress is minted.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enroll_email_channel_mints_scoped_inbound_address() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let account = "claude-subscription";

    let intent = intent(
        account,
        EnrollPurpose::SessionOnly,
        AutonomyLevel::PlusEmail,
        vec![EnrollFactor::EmailChannel],
    );
    let template = AddressTemplate::for_mail_domain(TEST_MAIL_DOMAIN).unwrap();
    let mut inputs = base_inputs("pass");
    inputs.inbound_address_template = Some(template.clone());
    inputs.user_slug = Some(UserSlug::new("alice").unwrap());

    let outcome = perform_enrollment(&config, &intent, &inputs)
        .await
        .expect("email channel enrollment");
    let address = match &outcome.enrolled[0] {
        EnrolledFactor::EmailChannel { address } => address.clone(),
        other => panic!("expected an email channel, got {other:?}"),
    };
    assert!(
        address.ends_with(&format!("@{TEST_MAIL_DOMAIN}")),
        "bound to the inbound mail domain: {address}"
    );
    // The minted address parses back as the user's credential-bearing login
    // purpose, with a high-entropy token (never a guessable value).
    let parsed = template.parse(&address).expect("minted address parses");
    assert_eq!(parsed.slug.as_ref().map(UserSlug::as_str), Some("alice"));
    assert_eq!(parsed.purpose_name(), "login");
    let token = parsed.token().expect("login purpose carries a token");
    assert_eq!(token.as_str().len(), 26, "128-bit base32hex token");
}

#[tokio::test]
async fn enroll_email_channel_without_template_is_a_hard_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let intent = intent(
        "acct",
        EnrollPurpose::SessionOnly,
        AutonomyLevel::PlusEmail,
        vec![EnrollFactor::EmailChannel],
    );
    let mut inputs = base_inputs("pass");
    inputs.user_slug = Some(UserSlug::new("alice").unwrap());
    let err = perform_enrollment(&config, &intent, &inputs)
        .await
        .expect_err("an unconfigured inbound address template must fail");
    assert!(matches!(err, Error::Validation(_)), "got {err}");
}

#[tokio::test]
async fn enroll_email_channel_without_required_slug_is_a_hard_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let intent = intent(
        "acct",
        EnrollPurpose::SessionOnly,
        AutonomyLevel::PlusEmail,
        vec![EnrollFactor::EmailChannel],
    );
    let mut inputs = base_inputs("pass");
    inputs.inbound_address_template =
        Some(AddressTemplate::for_mail_domain(TEST_MAIL_DOMAIN).unwrap());
    let err = perform_enrollment(&config, &intent, &inputs)
        .await
        .expect_err("a {slug} template without a user slug must fail");
    assert!(matches!(err, Error::Validation(_)), "got {err}");
}

// ---------------------------------------------------------------------------
// mint_issued_token purpose — setup-token minted + stored via the mock transport.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mint_issued_token_mints_and_stores_shared_setup_token() {
    let (base, _handle) = spawn_mock(ServerConfig {
        drift: true,
        ..Default::default()
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";

    let intent = intent(
        account,
        EnrollPurpose::MintIssuedToken,
        AutonomyLevel::StoredFactors,
        vec![],
    );
    let mut inputs = base_inputs(passphrase);
    let transport = HttpLoginTransport::new().expect("transport");
    inputs.token_minter = Some(Arc::new(LoginDriverMinter::new(
        transport,
        base.clone(),
        DeferredChallengeHook,
    )));

    let outcome = perform_enrollment(&config, &intent, &inputs).await.expect("mint issued token");
    assert_eq!(outcome.enrolled.len(), 1);
    match &outcome.enrolled[0] {
        EnrolledFactor::IssuedToken { mint_count, .. } => {
            assert!(mint_count.is_some(), "mock reported a mint count");
        }
        other => panic!("expected an issued token, got {other:?}"),
    }

    // The minted token is stored as the shared fleet-wide object and decrypts on
    // any executor.
    let exec = ExecutorId::new("executor-b").unwrap();
    let stored = read_shared_setup_token(&config, account, Some(&exec), passphrase)
        .await
        .expect("second executor decrypts the stored setup-token");
    assert!(
        stored[CLAUDE_SETUP_TOKEN_ENV]
            .as_str()
            .unwrap_or_default()
            .contains("mock-password-token-"),
        "a genuine minted token is stored: {stored:?}"
    );
}

#[tokio::test]
async fn mint_issued_token_without_minter_is_a_hard_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let intent = intent(
        "acct",
        EnrollPurpose::MintIssuedToken,
        AutonomyLevel::StoredFactors,
        vec![],
    );
    let inputs = base_inputs("pass");
    let err = perform_enrollment(&config, &intent, &inputs)
        .await
        .expect_err("missing minter seam must fail");
    assert!(matches!(err, Error::Validation(_)), "got {err}");
}

// ---------------------------------------------------------------------------
// Combined — multiple factors + a minted token in one intent.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_enrollment_runs_every_requested_driver() {
    let (base, _handle) = spawn_mock(ServerConfig {
        drift: true,
        ..Default::default()
    })
    .await;
    let http = reqwest::Client::new();

    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";

    let intent = intent(
        account,
        EnrollPurpose::MintIssuedToken,
        AutonomyLevel::PlusEmail,
        vec![
            EnrollFactor::Passkey,
            EnrollFactor::Totp,
            EnrollFactor::EmailChannel,
        ],
    );
    let mut inputs = base_inputs(passphrase);
    inputs.totp_seed_base32 = Some(RFC6238_BASE32.to_string());
    inputs.inbound_address_template =
        Some(AddressTemplate::for_mail_domain(TEST_MAIL_DOMAIN).unwrap());
    inputs.user_slug = Some(UserSlug::new("alice").unwrap());
    inputs.passkey = Some(PasskeyInputs {
        label: "passkey-1".to_string(),
        rp_id: "ah-cred-mock".to_string(),
        origin: "https://ah-cred-mock".to_string(),
        credential_id: b"m17-full".to_vec(),
    });
    inputs.passkey_registrar = Some(Arc::new(MockRpRegistrar {
        base: base.clone(),
        client: http.clone(),
    }));
    inputs.token_minter = Some(Arc::new(LoginDriverMinter::new(
        HttpLoginTransport::new().unwrap(),
        base.clone(),
        DeferredChallengeHook,
    )));

    let outcome = perform_enrollment(&config, &intent, &inputs).await.expect("full enrollment");

    // Dispatch order: the enroll list, then the issued-token purpose.
    assert_eq!(outcome.enrolled.len(), 4);
    assert!(matches!(
        outcome.enrolled[0],
        EnrolledFactor::Passkey { .. }
    ));
    assert!(matches!(outcome.enrolled[1], EnrolledFactor::Totp { .. }));
    assert!(matches!(
        outcome.enrolled[2],
        EnrolledFactor::EmailChannel { .. }
    ));
    assert!(matches!(
        outcome.enrolled[3],
        EnrolledFactor::IssuedToken { .. }
    ));
    assert_eq!(outcome.account, account);
    assert_eq!(outcome.autonomy, AutonomyLevel::PlusEmail);
}
