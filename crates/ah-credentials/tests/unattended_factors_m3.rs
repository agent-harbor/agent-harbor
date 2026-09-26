// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3 verification — unattended-authentication factors + the autonomy dial.
//!
//! Every test is HERMETIC against the M0 mock provider (`ah-cred-test-server`,
//! spawned in-process on loopback): no network, no real provider. TOTP flows run
//! through the M2 login-driver (`ClaudeSetupTokenAdapter::drive`) with the M3
//! authenticator-backed challenge hook; WebAuthn runs a genuine soft-token
//! assertion the mock verifies as a real relying party. The browser + CDP
//! virtual-authenticator leg of the AH-managed login passkey is exercised by the
//! Playwright cred-harness spec.

use std::net::SocketAddr;
use std::sync::Arc;

use ah_authenticator::{
    AuthenticatorService, FactorChallenge, FactorKind, RecordingAuditSink, SoftTokenCredential,
    TrustLevel,
};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::Error;
use ah_credentials::config::CredentialsConfig;
use ah_credentials::login_driver::{HttpLoginTransport, capture_setup_token};
use ah_credentials::two_factor::{
    AuthenticatorChallengeHook, AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink,
    VaultTwoFactorStore, registry_with_vault_factor,
};

/// RFC 6238 Appendix B seed (Base32), SHA-1 / 6 digits / 30s — the ubiquitous
/// authenticator-app profile both the vault store and the mock use.
const RFC6238_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const OTHER_SEED_BASE32: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

/// Failed revocation must be reported while the stored capability is still usable.
#[cfg(unix)]
#[tokio::test]
async fn factor_removal_reports_failure_and_revokes_existing_authenticator_on_success() {
    use ah_authenticator::{AuthenticatorError, AuthenticatorService};
    use ah_credentials::test_utils::TestLog;
    use std::os::unix::fs::PermissionsExt;

    let log = TestLog::new(&format!("factor-revocation-{}", uuid::Uuid::new_v4()));
    let tmp = tempfile::tempdir().unwrap();
    let store = VaultTwoFactorStore::new(test_config(tmp.path()), "fixture-passphrase");
    let path = store.enroll_totp("account", "totp", RFC6238_BASE32).await.unwrap();
    let audit = Arc::new(RecordingAuditSink::new());
    let authenticator = store.authenticator("account", "totp", audit.clone());
    let challenge = FactorChallenge::totp("account");
    assert!(authenticator.satisfy(&challenge).await.is_ok());

    // A read-only directory still permits using the factor, but forbids unlink.
    let parent = path.parent().unwrap();
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = store.remove("account", "totp").await;
    // Restore permissions before assertions so even a failure cleans up its fixture.
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    log.append(format!(
        "remove from non-writable directory returned {result:?}"
    ));
    assert!(path.is_file(), "test fixture must prevent removal");
    assert!(authenticator.satisfy(&challenge).await.is_ok());
    log.append("the existing authenticator still solved after the failed removal");
    assert!(
        matches!(result, Err(Error::Io(ref error)) if error.kind() == std::io::ErrorKind::PermissionDenied),
        "must report failed revocation instead of claiming the still-usable factor was removed"
    );
    assert_eq!(store.list("account").await.unwrap().len(), 1);

    assert!(store.remove("account", "totp").await.unwrap());
    assert!(!path.exists());
    assert!(store.list("account").await.unwrap().is_empty());
    let decryptions = audit.len();
    let revoked = authenticator.satisfy(&challenge).await;
    assert!(
        matches!(revoked, Err(AuthenticatorError::WebAuthn(ref message)) if message.contains("no 2FA factor")),
        "a previously created authenticator must not solve after successful removal"
    );
    assert_eq!(
        audit.len(),
        decryptions,
        "revoked factor must never decrypt"
    );
    assert!(
        !store.remove("account", "totp").await.unwrap(),
        "repeated removal is idempotent"
    );
    log.append("successful removal disabled the existing authenticator and removed metadata");
}

/// Decrypting a valid secret and then rejecting its factor type is still a
/// secret read. The audit must precede all fallible payload processing.
#[tokio::test]
async fn rejected_factor_type_still_audits_the_decrypted_secret() {
    let log = ah_credentials::test_utils::TestLog::new(&format!(
        "rejected_factor_type_still_audits_the_decrypted_secret-{}",
        uuid::Uuid::now_v7()
    ));
    let temp = tempfile::tempdir().unwrap();
    let config = test_config(temp.path());
    let store = VaultTwoFactorStore::new(config.clone(), "review-fixture-passphrase");
    let account = "review-account";
    store.enroll_totp(account, "totp", RFC6238_BASE32).await.unwrap();
    let credential = SoftTokenCredential::generate().unwrap();
    store
        .enroll_passkey(
            account,
            "passkey",
            &credential,
            b"review-credential",
            "example.test",
            "https://example.test",
        )
        .await
        .unwrap();
    let private_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential.private_key_pkcs8_der);

    for (label, challenge, actual_kind, expected_error) in [
        (
            "totp",
            FactorChallenge::webauthn(account, vec![0x42; 32]),
            FactorKind::Totp,
            "stored factor is not a passkey",
        ),
        (
            "passkey",
            FactorChallenge::totp(account),
            FactorKind::WebAuthn,
            "stored factor is not a TOTP seed",
        ),
    ] {
        let audit = Arc::new(RecordingAuditSink::new());
        let auth = store.authenticator(account, label, audit.clone());
        let error = auth.satisfy(&challenge).await.expect_err("factor type mismatch must fail");
        log.append(error.to_string());
        assert!(
            error.to_string().contains(expected_error),
            "exercise the post-decryption error"
        );
        let events = audit.events();
        let rendered = serde_json::to_string(&events).unwrap();
        log.append(&rendered);
        assert_eq!(
            events.len(),
            1,
            "every successful decryption requires an audit, even on rejection"
        );
        assert_eq!(events[0].kind, actual_kind);
        assert_eq!(events[0].account, account);
        assert_eq!(events[0].action, "two_factor_secret_decrypted");
        assert_eq!(events[0].tier, ah_authenticator::SecretTier::TwoFactor);
        for secret in [
            RFC6238_BASE32,
            private_b64.as_str(),
            "review-fixture-passphrase",
        ] {
            assert!(
                !rendered.contains(secret),
                "audit must not disclose the decrypted material"
            );
        }
    }

    // A failed decryption is not reported as a successful secret read.
    let wrong_store = VaultTwoFactorStore::new(config, "wrong-passphrase");
    let audit = Arc::new(RecordingAuditSink::new());
    assert!(
        wrong_store
            .authenticator(account, "totp", audit.clone())
            .satisfy(&FactorChallenge::totp(account))
            .await
            .is_err()
    );
    assert!(audit.is_empty());
}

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

async fn set_totp_secret(http: &reqwest::Client, base: &str, seed_base32: &str) {
    let resp = http
        .post(format!("{base}/api/totp-secret"))
        .json(&serde_json::json!({ "secret_base32": seed_base32 }))
        .send()
        .await
        .expect("set totp secret");
    assert!(
        resp.status().is_success(),
        "set totp secret: {}",
        resp.status()
    );
}

// ---------------------------------------------------------------------------
// Test 1 — unattended TOTP relogin against the mock, end to end.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_unattended_totp_relogin_against_mock() {
    // The mock demands a TOTP second factor and verifies the code against the
    // enrolled seed (drift on so a genuine re-mint is observable).
    let (base, _handle) = spawn_mock(ServerConfig {
        require_2fa: true,
        drift: true,
        ..Default::default()
    })
    .await;
    let http = reqwest::Client::new();
    set_totp_secret(&http, &base, RFC6238_BASE32).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";

    // Enroll the SAME seed in the vault as a sealed SecretTier::TwoFactor object.
    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    store.enroll_totp(account, "totp-1", RFC6238_BASE32).await.expect("enroll seed");

    // Wire the vault factor into a registry and drive the login unattended.
    let audit: Arc<RecordingAuditSink> = Arc::new(RecordingAuditSink::new());
    let authenticator = store.authenticator(account, "totp-1", audit.clone());
    let registry = registry_with_vault_factor(authenticator, TrustLevel::StoredSecret);
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, account, &policy, &requests);

    let transport = HttpLoginTransport::new().expect("transport");
    let captured = capture_setup_token(&transport, &base, &hook)
        .await
        .expect("2FA login completes unattended from the vault-sealed seed");

    assert!(
        captured.access_token.contains("mock-password-token-"),
        "captured a genuinely minted token: {}",
        captured.access_token
    );
    // The decryption of the sealed seed emitted exactly one audit event.
    assert_eq!(audit.len(), 1, "one 2FA-secret decryption audit event");
    assert_eq!(audit.events()[0].kind, FactorKind::Totp);
    assert_eq!(audit.events()[0].account, account);
    assert!(requests.is_empty(), "no human escalation was needed");

    // Negative control: a MISMATCHED enrolled seed yields a wrong code the mock
    // rejects — proving the mock genuinely verifies the factor.
    let tmp2 = tempfile::tempdir().expect("tempdir");
    let config2 = test_config(tmp2.path());
    let store2 = VaultTwoFactorStore::new(config2.clone(), passphrase);
    store2
        .enroll_totp(account, "totp-1", OTHER_SEED_BASE32)
        .await
        .expect("enroll wrong seed");
    let audit2: Arc<RecordingAuditSink> = Arc::new(RecordingAuditSink::new());
    let registry2 = registry_with_vault_factor(
        store2.authenticator(account, "totp-1", audit2.clone()),
        TrustLevel::StoredSecret,
    );
    let hook2 = AuthenticatorChallengeHook::new(&registry2, account, &policy, &requests);
    let err = capture_setup_token(&transport, &base, &hook2)
        .await
        .expect_err("a wrong TOTP code must be rejected by the mock");
    assert!(matches!(err, Error::LoginFlow(_)), "got: {err}");
}

// ---------------------------------------------------------------------------
// Test 5 — a seed enrolled on executor A syncs via the vault and solves on B.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_totp_seed_syncs_and_solves_on_second_executor() {
    let (base, _handle) = spawn_mock(ServerConfig {
        require_2fa: true,
        drift: true,
        ..Default::default()
    })
    .await;
    let http = reqwest::Client::new();
    set_totp_secret(&http, &base, RFC6238_BASE32).await;

    // ONE shared vault directory — the synced fleet vault both executors read.
    let vault_dir = tempfile::tempdir().expect("tempdir");
    let config = test_config(vault_dir.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";

    // Executor A enrolls the seed (writes the sealed shared object).
    let store_a = VaultTwoFactorStore::new(config.clone(), passphrase);
    let sealed_path =
        store_a.enroll_totp(account, "totp-1", RFC6238_BASE32).await.expect("A enrolls");

    // The object is one shared file (not under a per-executor subtree) and is
    // genuine ciphertext at rest.
    assert!(
        !sealed_path.to_string_lossy().contains("executors"),
        "the factor is a shared object, not per-executor: {}",
        sealed_path.display()
    );
    let raw = std::fs::read(&sealed_path).expect("read sealed bytes");
    assert!(
        !String::from_utf8_lossy(&raw).contains(RFC6238_BASE32),
        "the seed must not be stored in cleartext"
    );

    // Executor B is a DISTINCT store over the SAME synced vault dir. It solves the
    // challenge unattended from the shared seed.
    let store_b = VaultTwoFactorStore::new(config.clone(), passphrase);
    let audit_b: Arc<RecordingAuditSink> = Arc::new(RecordingAuditSink::new());
    let registry_b = registry_with_vault_factor(
        store_b.authenticator(account, "totp-1", audit_b.clone()),
        TrustLevel::StoredSecret,
    );
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook_b = AuthenticatorChallengeHook::new(&registry_b, account, &policy, &requests);

    let transport = HttpLoginTransport::new().expect("transport");
    let captured = capture_setup_token(&transport, &base, &hook_b)
        .await
        .expect("executor B solves the synced seed unattended");
    assert!(captured.access_token.contains("mock-password-token-"));
    assert_eq!(audit_b.len(), 1, "executor B audited its own decryption");

    // A wrong fleet passphrase cannot decrypt the shared object.
    let wrong = VaultTwoFactorStore::new(config.clone(), "wrong-passphrase");
    let audit_w: Arc<RecordingAuditSink> = Arc::new(RecordingAuditSink::new());
    let registry_w = registry_with_vault_factor(
        wrong.authenticator(account, "totp-1", audit_w),
        TrustLevel::StoredSecret,
    );
    let hook_w = AuthenticatorChallengeHook::new(&registry_w, account, &policy, &requests);
    assert!(
        capture_setup_token(&transport, &base, &hook_w).await.is_err(),
        "a wrong fleet passphrase must not decrypt the shared factor"
    );
}

// ---------------------------------------------------------------------------
// Test 2 — a mock WebAuthn challenge satisfied by the ES256 soft-token signer
// over a vault-sealed credential.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_unattended_webauthn_softpasskey_relogin_against_mock() {
    let (base, _handle) = spawn_mock(ServerConfig::default()).await;
    let http = reqwest::Client::new();

    let tmp = tempfile::tempdir().expect("tempdir");
    let config = test_config(tmp.path());
    let account = "claude-subscription";
    let passphrase = "fleet-vault-passphrase";
    let rp_id = "ah-cred-mock";
    let origin = "https://ah-cred-mock";
    let credential_id = b"m3-softpasskey".to_vec();
    let credential_id_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential_id);

    // Mint a soft-passkey; seal the PRIVATE key in the vault; register the PUBLIC
    // key on the (mock) provider.
    let credential = SoftTokenCredential::generate().expect("mint soft-passkey");
    let public_key_sec1_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential.public_key_sec1);

    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    let sealed_path = store
        .enroll_passkey(
            account,
            "passkey-1",
            &credential,
            &credential_id,
            rp_id,
            origin,
        )
        .await
        .expect("seal passkey private key");

    // The private key is sealed ciphertext at rest (never cleartext).
    let private_b64 = data_encoding::BASE64URL_NOPAD.encode(&credential.private_key_pkcs8_der);
    let raw = std::fs::read(&sealed_path).expect("read sealed passkey");
    assert!(
        !String::from_utf8_lossy(&raw).contains(&private_b64),
        "the passkey private key must not be stored in cleartext"
    );

    let reg = http
        .post(format!("{base}/api/webauthn/register"))
        .json(&serde_json::json!({
            "credential_id": credential_id_b64,
            "public_key_sec1": public_key_sec1_b64,
            "rp_id": rp_id,
            "origin": origin,
        }))
        .send()
        .await
        .expect("register public key");
    assert!(reg.status().is_success(), "register: {}", reg.status());

    // The relying party issues a fresh challenge.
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

    // Satisfy it with the vault-sealed credential via the registry (audited).
    let audit: Arc<RecordingAuditSink> = Arc::new(RecordingAuditSink::new());
    let registry = registry_with_vault_factor(
        store.authenticator(account, "passkey-1", audit.clone()),
        TrustLevel::Hardware,
    );
    let response = registry
        .satisfy(&FactorChallenge::webauthn(account, challenge_bytes))
        .await
        .expect("soft-token produced an assertion");
    let assertion_json = response.take_value().expect("assertion value");
    assert_eq!(audit.len(), 1, "one WebAuthn-secret decryption audit event");
    assert_eq!(audit.events()[0].kind, FactorKind::WebAuthn);

    // The mock verifies the assertion as a real relying party and mints.
    let assertion: serde_json::Value =
        serde_json::from_str(&assertion_json).expect("assertion is JSON");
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
        "assertion accepted: {body}"
    );
    assert!(
        body["access_token"]
            .as_str()
            .unwrap_or_default()
            .contains("mock-webauthn-token-"),
        "a token was minted on a verified assertion: {body}"
    );

    // Negative: a tampered signature is rejected by the relying party. Issue a
    // fresh challenge, sign it, flip a signature byte, and expect a rejection.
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
    let resp2 = registry
        .satisfy(&FactorChallenge::webauthn(account, cb2))
        .await
        .expect("assertion 2");
    let mut tampered: serde_json::Value =
        serde_json::from_str(&resp2.take_value().unwrap()).unwrap();
    // Corrupt the signature (swap it for a different, valid-length b64url blob).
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

// ---------------------------------------------------------------------------
// Test 4 — the autonomy policy gates factor use; a refusal raises a durable
// LoginRequest.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_autonomy_policy_gates_factor_use() {
    // Pure-policy checks first (no I/O).
    let mut policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
    policy.set_account("locked", AutonomyLevel::HumanAlways);
    // A stored-factors account may use TOTP/WebAuthn but not SMS (needs +SMS).
    assert!(policy.permits("fleet-acct", FactorKind::Totp));
    assert!(policy.permits("fleet-acct", FactorKind::WebAuthn));
    assert!(!policy.permits("fleet-acct", FactorKind::Sms));
    // A Human-always account may use nothing unattended.
    assert!(!policy.permits("locked", FactorKind::Totp));

    // End to end: a Human-always account refuses the TOTP factor and raises a
    // durable LoginRequest instead of using the (enrolled, present) seed.
    let (base, _handle) = spawn_mock(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    let http = reqwest::Client::new();
    set_totp_secret(&http, &base, RFC6238_BASE32).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let config = test_config(tmp.path());
    let account = "locked";
    let passphrase = "fleet-vault-passphrase";

    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    store.enroll_totp(account, "totp-1", RFC6238_BASE32).await.expect("enroll seed");

    let audit: Arc<RecordingAuditSink> = Arc::new(RecordingAuditSink::new());
    let registry = registry_with_vault_factor(
        store.authenticator(account, "totp-1", audit.clone()),
        TrustLevel::StoredSecret,
    );
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, account, &policy, &requests);

    let transport = HttpLoginTransport::new().expect("transport");
    let err = capture_setup_token(&transport, &base, &hook)
        .await
        .expect_err("a Human-always account must not complete unattended");
    assert!(matches!(err, Error::LoginFlow(_)), "got: {err}");

    // Exactly one durable LoginRequest was raised, for this account + factor.
    let raised = requests.requests();
    assert_eq!(raised.len(), 1, "one durable LoginRequest raised");
    assert_eq!(raised[0].account, account);
    assert_eq!(raised[0].factor, FactorKind::Totp);
    // The gated factor was NEVER decrypted (refused before satisfy).
    assert!(audit.is_empty(), "a refused factor is never decrypted");
}
