// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone **M16** verification: the production WebAuthn assertion signer
//! ([`SoftTokenAssertionSigner`]) produces an assertion that a relying party
//! can verify against the registered credential's public key — exactly as
//! [WebAuthn §7.2 "Verifying an Authentication Assertion"][verify] prescribes.
//!
//! The "virtual authenticator" is [`SoftTokenCredential::generate`]: it mints a
//! P-256 (ES256) key pair, the private key is sealed in the stricter-tier vault
//! (the passkey handle) and the public key is registered with the relying party.
//! The production signer then signs a server challenge and the test verifies the
//! resulting assertion with relying-party logic implemented directly on `p256`
//! (decode `clientDataJSON`, check `type`/`challenge`/`origin`, recompute
//! `SHA-256(clientDataJSON)`, verify the ECDSA-P256 signature over
//! `authenticatorData || clientDataHash`, and check the `rpIdHash` / UP flag).
//!
//! Negative cases confirm a tampered challenge and a wrong public key both fail.
//!
//! [verify]: https://www.w3.org/TR/webauthn-3/#sctn-verifying-assertion

use ah_authenticator::{
    AuthenticatorService, FactorChallenge, RecordingAuditSink, SoftTokenAssertionSigner,
    SoftTokenCredential, TwoFactorSeedStore, WebAuthnAssertionSigner, WebAuthnVaultAuthenticator,
};
use ah_vault_crypto::SymmetricKey;
use data_encoding::BASE64URL_NOPAD;
use p256::EncodedPoint;
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use sha2::{Digest, Sha256};

const RP_ID: &str = "login.agent-harbor.com";

/// Relying-party verification of a WebAuthn assertion, per WebAuthn §7.2.
///
/// Returns `Ok(())` only if every check the spec mandates for our ES256
/// credential passes. `public_key_sec1` is the SEC1-uncompressed public key the
/// RP stored at registration.
fn relying_party_verify(
    public_key_sec1: &[u8],
    expected_challenge: &[u8],
    expected_rp_id: &str,
    expected_origin: &str,
    authenticator_data: &[u8],
    client_data_json: &[u8],
    signature_der: &[u8],
) -> Result<(), String> {
    // 1. Parse clientDataJSON and check type / challenge / origin (§7.2 steps 7-10).
    let client_data: serde_json::Value =
        serde_json::from_slice(client_data_json).map_err(|e| format!("clientData JSON: {e}"))?;
    if client_data["type"] != "webauthn.get" {
        return Err("clientData.type != webauthn.get".into());
    }
    let got_challenge = client_data["challenge"].as_str().ok_or("clientData.challenge missing")?;
    let want_challenge = BASE64URL_NOPAD.encode(expected_challenge);
    if got_challenge != want_challenge {
        return Err("challenge mismatch".into());
    }
    if client_data["origin"].as_str() != Some(expected_origin) {
        return Err("origin mismatch".into());
    }

    // 2. authenticatorData: rpIdHash (32) || flags (1) || signCount (4) (§7.2 steps 11-14).
    if authenticator_data.len() < 37 {
        return Err("authenticatorData too short".into());
    }
    let rp_id_hash = Sha256::digest(expected_rp_id.as_bytes());
    if authenticator_data[..32] != rp_id_hash[..] {
        return Err("rpIdHash mismatch".into());
    }
    let flags = authenticator_data[32];
    if flags & 0x01 == 0 {
        return Err("User Present flag not set".into());
    }

    // 3. Reconstruct the signed message and verify the ES256 signature (§7.2 steps 15-17).
    let client_data_hash = Sha256::digest(client_data_json);
    let mut signed = Vec::with_capacity(authenticator_data.len() + client_data_hash.len());
    signed.extend_from_slice(authenticator_data);
    signed.extend_from_slice(&client_data_hash);

    let point = EncodedPoint::from_bytes(public_key_sec1).map_err(|e| format!("pubkey: {e}"))?;
    let verifying_key =
        VerifyingKey::from_encoded_point(&point).map_err(|e| format!("pubkey decode: {e}"))?;
    let signature = Signature::from_der(signature_der).map_err(|e| format!("sig DER: {e}"))?;
    verifying_key
        .verify(&signed, &signature)
        .map_err(|e| format!("signature verify: {e}"))?;
    Ok(())
}

#[tokio::test]
async fn test_webauthn_signer_produces_verifiable_assertion() {
    // --- Registration: the virtual authenticator mints a credential ----------
    let credential = SoftTokenCredential::generate().expect("generate credential");
    let credential_id = b"m16-credential-id".to_vec();

    // The private key is the passkey handle sealed in the stricter-tier vault.
    let store = TwoFactorSeedStore::new(SymmetricKey::generate());
    store
        .enroll_raw("acme/login", &credential.private_key_pkcs8_der)
        .expect("enroll passkey handle");

    // The relying party stores the public key at registration time.
    let registered_public_key = credential.public_key_sec1.clone();

    // --- Production wiring: the default soft-token signer ----------------------
    let auth = WebAuthnVaultAuthenticator::production(
        store,
        RP_ID,
        credential_id.clone(),
        RecordingAuditSink::new(),
    );
    let expected_origin = format!("https://{RP_ID}");

    // --- Server issues a challenge; signer produces the assertion -------------
    let server_challenge = b"server-issued-random-challenge-32by".to_vec();
    let challenge = FactorChallenge::webauthn("acme/login", server_challenge.clone());
    let resp = auth.satisfy(&challenge).await.expect("assertion produced");

    // Decode the opaque response value (base64url JSON the RP would receive).
    let value = resp.take_value().expect("assertion value");
    let blob: serde_json::Value = serde_json::from_str(&value).expect("assertion JSON");
    let decode = |k: &str| BASE64URL_NOPAD.decode(blob[k].as_str().expect(k).as_bytes()).expect(k);
    let authenticator_data = decode("authenticatorData");
    let client_data_json = decode("clientDataJSON");
    let signature_der = decode("signature");
    let asserted_credential_id = decode("credentialId");
    assert_eq!(asserted_credential_id, credential_id);

    // --- Positive: a relying party verifies the assertion --------------------
    relying_party_verify(
        &registered_public_key,
        &server_challenge,
        RP_ID,
        &expected_origin,
        &authenticator_data,
        &client_data_json,
        &signature_der,
    )
    .expect("relying party must accept a genuine assertion");

    // --- Negative 1: a tampered challenge must fail --------------------------
    let mut tampered_challenge = server_challenge.clone();
    tampered_challenge[0] ^= 0xff;
    let err = relying_party_verify(
        &registered_public_key,
        &tampered_challenge,
        RP_ID,
        &expected_origin,
        &authenticator_data,
        &client_data_json,
        &signature_der,
    )
    .expect_err("tampered challenge must be rejected");
    assert!(err.contains("challenge mismatch"), "got: {err}");

    // --- Negative 2: a wrong (unrelated) public key must fail ----------------
    let other = SoftTokenCredential::generate().expect("other credential");
    let err = relying_party_verify(
        &other.public_key_sec1,
        &server_challenge,
        RP_ID,
        &expected_origin,
        &authenticator_data,
        &client_data_json,
        &signature_der,
    )
    .expect_err("wrong key must be rejected");
    assert!(err.contains("signature verify"), "got: {err}");
}

/// The signer rejects an empty challenge and an empty / malformed key without
/// producing an assertion.
#[tokio::test]
async fn test_soft_token_signer_rejects_bad_inputs() {
    let credential = SoftTokenCredential::generate().expect("generate credential");
    let signer = SoftTokenAssertionSigner::new(RP_ID, b"cred".to_vec());

    // Empty challenge.
    assert!(signer.assert(&credential.private_key_pkcs8_der, b"").is_err());
    // Empty key.
    assert!(signer.assert(b"", b"challenge").is_err());
    // Malformed (non-PKCS#8) key.
    assert!(signer.assert(b"not-a-key", b"challenge").is_err());
}

/// The monotonic signature counter increments across assertions (WebAuthn §6.1).
#[tokio::test]
async fn test_soft_token_signature_counter_increments() {
    let credential = SoftTokenCredential::generate().expect("generate credential");
    let signer = SoftTokenAssertionSigner::new(RP_ID, b"cred".to_vec());

    let a = signer
        .assert(&credential.private_key_pkcs8_der, b"challenge-1")
        .expect("assertion 1");
    let b = signer
        .assert(&credential.private_key_pkcs8_der, b"challenge-2")
        .expect("assertion 2");

    let count = |ad: &[u8]| u32::from_be_bytes([ad[33], ad[34], ad[35], ad[36]]);
    assert!(count(&b.authenticator_data) > count(&a.authenticator_data));
}

/// Adopting a PKCS#8 key from an external authenticator (the M17 CDP
/// virtual-authenticator enrollment path) derives the same public key the
/// authenticator reported, and refuses a document that is not a P-256 key.
#[tokio::test]
async fn test_soft_token_credential_adopts_an_external_pkcs8_key() {
    let minted = SoftTokenCredential::generate().expect("generate credential");
    let adopted = SoftTokenCredential::from_pkcs8_der(minted.private_key_pkcs8_der.clone())
        .expect("adopt the PKCS#8 key");
    assert_eq!(adopted.public_key_sec1, minted.public_key_sec1);

    assert!(
        SoftTokenCredential::from_pkcs8_der(zeroize::Zeroizing::new(b"not-a-key".to_vec()))
            .is_err()
    );
}
