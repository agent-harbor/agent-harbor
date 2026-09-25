// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Genuine relying-party verification for the mock provider (Credential-Automation
//! M3).
//!
//! The M0 mock originally accepted any WebAuthn "submit" and any TOTP code. M3
//! needs the mock to behave like a *real* relying party so the unattended-factor
//! flows it verifies are genuine, not rubber-stamped:
//!
//! * [`WebAuthnRp`] registers a credential's public key (the AH-managed login
//!   passkey's public half, or a soft-token's public key), issues fresh
//!   challenges, and **verifies the ES256 assertion** a CDP virtual authenticator
//!   / the [`ah_authenticator`]-style soft-token signer produces — exactly as
//!   [WebAuthn §7.2](https://www.w3.org/TR/webauthn-3/#sctn-verifying-assertion)
//!   prescribes (parse `clientDataJSON`, check `type`/`challenge`/`origin`,
//!   recompute `SHA-256(clientDataJSON)`, verify the ECDSA-P256 signature over
//!   `authenticatorData || clientDataHash`, and check the `rpIdHash` / UP flag).
//! * [`verify_totp`] validates a submitted code against an enrolled RFC 6238 seed
//!   (with a ±1 step window), so a TOTP challenge is only satisfied by a code
//!   derived from the *actual* enrolled seed.
//!
//! An **attestation-enforcing** relying party is modeled by refusing to register
//! a non-attested software passkey at all (attestation is a registration-time
//! property); the AH-managed-login-passkey flow then falls back to human
//! escalation, as the spec requires.

use std::collections::HashMap;

use data_encoding::{BASE32_NOPAD, BASE64URL_NOPAD};
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::EncodePrivateKey;
use p256::{EncodedPoint, ecdsa::SigningKey};
use sha2::{Digest, Sha256};

/// A registered relying-party credential (the public half the provider stores at
/// enrollment, plus the rp-id / origin it will bind assertions to).
#[derive(Debug, Clone)]
pub struct Registration {
    /// SEC1-uncompressed public key (`0x04 || X || Y`).
    pub public_key_sec1: Vec<u8>,
    /// The relying-party id whose SHA-256 must appear in `authenticatorData`.
    pub rp_id: String,
    /// The origin that must appear in `clientDataJSON`.
    pub origin: String,
}

/// A freshly minted AH-managed login passkey: the keypair the enrollment ceremony
/// produces. The private key is what AH seals in its vault and loads into the
/// driven browser's virtual authenticator; the public key is what the user
/// registers on the provider account.
#[derive(Debug, Clone)]
pub struct MintedManagedPasskey {
    /// Opaque credential id (base64url, no padding).
    pub credential_id_b64url: String,
    /// The credential's P-256 private key, PKCS#8 DER, base64url (no padding).
    pub private_key_pkcs8_b64url: String,
    /// The credential's SEC1-uncompressed public key, base64url (no padding).
    pub public_key_sec1_b64url: String,
}

/// The mock relying party: registered credentials + the last-issued challenge.
#[derive(Debug, Default)]
pub struct WebAuthnRp {
    /// credential_id (base64url) -> registration.
    registrations: HashMap<String, Registration>,
    /// The most recently issued (base64url) challenge, keyed by credential id.
    pending: HashMap<String, Vec<u8>>,
    /// Monotonic counter so minted credential ids are distinct.
    counter: u64,
}

impl WebAuthnRp {
    /// Register a credential's public key. Returns the credential id it is keyed
    /// under.
    pub fn register(
        &mut self,
        credential_id_b64url: String,
        public_key_sec1: Vec<u8>,
        rp_id: String,
        origin: String,
    ) {
        self.registrations.insert(
            credential_id_b64url,
            Registration {
                public_key_sec1,
                rp_id,
                origin,
            },
        );
    }

    /// Whether a credential id is registered.
    pub fn is_registered(&self, credential_id_b64url: &str) -> bool {
        self.registrations.contains_key(credential_id_b64url)
    }

    /// The single registered credential id, if exactly one is registered (the
    /// common case for a ceremony page that has no id yet).
    pub fn sole_credential_id(&self) -> Option<String> {
        if self.registrations.len() == 1 {
            self.registrations.keys().next().cloned()
        } else {
            None
        }
    }

    /// Issue a fresh 32-byte challenge for `credential_id`, remember it, and
    /// return it base64url-encoded.
    pub fn issue_challenge(&mut self, credential_id_b64url: &str) -> String {
        let mut bytes = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut bytes);
        self.pending.insert(credential_id_b64url.to_string(), bytes.to_vec());
        BASE64URL_NOPAD.encode(&bytes)
    }

    /// The rp-id a ceremony page should present for `credential_id`.
    pub fn rp_id_for(&self, credential_id_b64url: &str) -> Option<String> {
        self.registrations.get(credential_id_b64url).map(|r| r.rp_id.clone())
    }

    /// Mint a new managed-passkey keypair and register its public key under a
    /// fresh credential id bound to `rp_id` / `origin`. Returns the material the
    /// enrollment ceremony needs (private key for the vault + the virtual
    /// authenticator, public key for the provider — here registered directly).
    pub fn mint_and_register_managed_passkey(
        &mut self,
        rp_id: String,
        origin: String,
    ) -> Result<MintedManagedPasskey, String> {
        let signing_key = SigningKey::random(&mut rand_core::OsRng);
        let pkcs8 = signing_key.to_pkcs8_der().map_err(|e| format!("pkcs8 encode: {e}"))?;
        let public_key_sec1 =
            signing_key.verifying_key().to_encoded_point(false).as_bytes().to_vec();

        self.counter += 1;
        let mut id = Vec::with_capacity(16);
        id.extend_from_slice(b"ah-managed-");
        id.extend_from_slice(&self.counter.to_be_bytes());
        let credential_id_b64url = BASE64URL_NOPAD.encode(&id);

        self.register(
            credential_id_b64url.clone(),
            public_key_sec1.clone(),
            rp_id,
            origin,
        );

        Ok(MintedManagedPasskey {
            credential_id_b64url,
            private_key_pkcs8_b64url: BASE64URL_NOPAD.encode(pkcs8.as_bytes()),
            public_key_sec1_b64url: BASE64URL_NOPAD.encode(&public_key_sec1),
        })
    }

    /// Verify a WebAuthn assertion (base64url fields) against the registered
    /// credential and the challenge previously issued for it. Consumes the
    /// pending challenge on success (single-use).
    pub fn verify_assertion(
        &mut self,
        credential_id_b64url: &str,
        authenticator_data_b64url: &str,
        client_data_json_b64url: &str,
        signature_b64url: &str,
    ) -> Result<(), String> {
        let reg = self
            .registrations
            .get(credential_id_b64url)
            .ok_or_else(|| "unknown credential id".to_string())?
            .clone();
        let expected_challenge = self
            .pending
            .remove(credential_id_b64url)
            .ok_or_else(|| "no pending challenge for credential".to_string())?;

        let decode = |what: &str, s: &str| {
            BASE64URL_NOPAD.decode(s.as_bytes()).map_err(|e| format!("{what} b64url: {e}"))
        };
        let authenticator_data = decode("authenticatorData", authenticator_data_b64url)?;
        let client_data_json = decode("clientDataJSON", client_data_json_b64url)?;
        let signature_der = decode("signature", signature_b64url)?;

        // 1. clientDataJSON: type / challenge / origin.
        let client_data: serde_json::Value = serde_json::from_slice(&client_data_json)
            .map_err(|e| format!("clientData JSON: {e}"))?;
        if client_data["type"] != "webauthn.get" {
            return Err("clientData.type != webauthn.get".into());
        }
        let got_challenge =
            client_data["challenge"].as_str().ok_or("clientData.challenge missing")?;
        if got_challenge != BASE64URL_NOPAD.encode(&expected_challenge) {
            return Err("challenge mismatch".into());
        }
        if client_data["origin"].as_str() != Some(reg.origin.as_str()) {
            return Err(format!(
                "origin mismatch (want {}, got {:?})",
                reg.origin,
                client_data["origin"].as_str()
            ));
        }

        // 2. authenticatorData: rpIdHash (32) || flags (1) || signCount (4).
        if authenticator_data.len() < 37 {
            return Err("authenticatorData too short".into());
        }
        let rp_id_hash = Sha256::digest(reg.rp_id.as_bytes());
        if authenticator_data[..32] != rp_id_hash[..] {
            return Err("rpIdHash mismatch".into());
        }
        if authenticator_data[32] & 0x01 == 0 {
            return Err("User Present flag not set".into());
        }

        // 3. Verify the ES256 signature over authenticatorData || SHA-256(clientDataJSON).
        let client_data_hash = Sha256::digest(&client_data_json);
        let mut signed = Vec::with_capacity(authenticator_data.len() + client_data_hash.len());
        signed.extend_from_slice(&authenticator_data);
        signed.extend_from_slice(&client_data_hash);

        let point =
            EncodedPoint::from_bytes(&reg.public_key_sec1).map_err(|e| format!("pubkey: {e}"))?;
        let verifying_key =
            VerifyingKey::from_encoded_point(&point).map_err(|e| format!("pubkey decode: {e}"))?;
        let signature = Signature::from_der(&signature_der).map_err(|e| format!("sig DER: {e}"))?;
        verifying_key
            .verify(&signed, &signature)
            .map_err(|e| format!("signature verify: {e}"))?;
        Ok(())
    }
}

/// Verify a submitted TOTP `code` against an enrolled Base32 `seed` at the
/// current time, tolerating a ±1 step window (RFC 6238 §5.2 clock-skew
/// allowance). SHA-1, 6 digits, 30-second period (the ubiquitous profile).
pub fn verify_totp(seed_base32: &str, code: &str, unix_secs: i64) -> bool {
    let cleaned: String = seed_base32
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let Ok(seed) = BASE32_NOPAD.decode(cleaned.as_bytes()) else {
        return false;
    };
    let period: i64 = 30;
    let base = unix_secs / period;
    for delta in [-1i64, 0, 1] {
        let counter = (base + delta).max(0) as u64;
        if hotp_sha1_6(&seed, counter) == code.trim() {
            return true;
        }
    }
    false
}

/// RFC 4226 HOTP with SHA-1, 6 digits.
fn hotp_sha1_6(seed: &[u8], counter: u64) -> String {
    let mut mac =
        <Hmac<sha1::Sha1> as Mac>::new_from_slice(seed).expect("HMAC accepts any key length");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let bin = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    format!("{:06}", bin % 1_000_000)
}
