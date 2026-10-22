// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production WebAuthn assertion signer (Milestone **M16**).
//!
//! [`SoftTokenAssertionSigner`] is a software authenticator that produces a
//! genuine, relying-party-verifiable WebAuthn assertion using the credential's
//! ES256 (P-256) private key. It is the default signer wired into
//! [`WebAuthnVaultAuthenticator`](crate::WebAuthnVaultAuthenticator) on the
//! production path; the M10 deterministic double remains available for unit
//! tests.
//!
//! # Why a `p256`-based ES256 soft-token (not `webauthn-authenticator-rs`)
//!
//! The milestone allows either `webauthn-authenticator-rs`' soft-token or a
//! `p256`-based ES256 assertion built to the spec. We use the latter because:
//!
//! - `p256` (with `ecdsa`/`pkcs8`) and `sha2` are **already in the workspace
//!   lockfile**, so no new transitive dependencies are added. The
//!   `webauthn-authenticator-rs` soft-token instead pulls a heavy tree
//!   (OpenSSL, USB/HID transports, async runtimes) that risks tripping the
//!   `--workspace --all-features` clippy pre-commit hook.
//! - ES256 (COSE alg `-7`, ECDSA-P256-SHA256) is the universally supported
//!   WebAuthn assertion algorithm, and the assertion this signer emits is
//!   verified by a real relying party exactly as the spec prescribes (see the
//!   M16 test, which verifies with `webauthn-rs`-style RP logic implemented on
//!   `p256`).
//!
//! A hardware CTAP2 / USB-HID transport (or platform passkey) is the remaining
//! swap: it implements the same [`WebAuthnAssertionSigner`] trait, leaving the
//! crate's store / audit / provenance logic unchanged.
//!
//! # Assertion construction
//!
//! Per [WebAuthn §6.3.3 (authenticatorGetAssertion)][get] and
//! [§6.1 (Authenticator Data)][authdata], the signer builds:
//!
//! - `clientDataJSON` — the serialized `CollectedClientData`:
//!   `{"type":"webauthn.get","challenge":<b64url(challenge)>,"origin":<origin>,"crossOrigin":false}`
//!   ([§5.8.1][ccd]).
//! - `authenticatorData` — `rpIdHash (32) || flags (1) || signCount (4)`
//!   ([§6.1][authdata]). `flags` sets UP (`0x01`) and UV (`0x04`); the signature
//!   counter is monotonic per credential.
//! - `signature` — ECDSA-P256 over `authenticatorData || SHA-256(clientDataJSON)`
//!   ([§6.3.3 step 12][get]), DER-encoded, as a relying party expects.
//!
//! [get]: https://www.w3.org/TR/webauthn-3/#sctn-op-get-assertion
//! [authdata]: https://www.w3.org/TR/webauthn-3/#sctn-authenticator-data
//! [ccd]: https://www.w3.org/TR/webauthn-3/#dictionary-client-data

use crate::error::AuthenticatorError;
use crate::webauthn::{WebAuthnAssertion, WebAuthnAssertionSigner};
use data_encoding::BASE64URL_NOPAD;
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use p256::pkcs8::DecodePrivateKey;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU32, Ordering};
use zeroize::Zeroizing;

/// Authenticator-data flag: User Present ([WebAuthn §6.1][f]).
///
/// [f]: https://www.w3.org/TR/webauthn-3/#authdata-flags
const FLAG_USER_PRESENT: u8 = 0x01;
/// Authenticator-data flag: User Verified ([WebAuthn §6.1][f]).
///
/// [f]: https://www.w3.org/TR/webauthn-3/#authdata-flags
const FLAG_USER_VERIFIED: u8 = 0x04;

/// Default relying-party id / origin used when a deployment does not override
/// them. Production callers should set the real RP id via the builder.
const DEFAULT_RP_ID: &str = "agent-harbor.com";

/// A software WebAuthn authenticator producing genuine ES256 assertions.
///
/// The decrypted passkey handle supplied to [`assert`](Self::assert) is the
/// credential's P-256 private key encoded as **PKCS#8 DER** (the form produced
/// by [`SoftTokenCredential::generate`]). The signer never retains the key
/// beyond the call and zeroizes its working copy.
///
/// The relying-party id (hashed into `authenticatorData`) and the origin
/// (embedded in `clientDataJSON`) are fixed per signer instance; the per-call
/// challenge comes from the [`FactorChallenge`](crate::FactorChallenge).
#[derive(Debug)]
pub struct SoftTokenAssertionSigner {
    rp_id: String,
    origin: String,
    credential_id: Vec<u8>,
    sign_count: AtomicU32,
}

impl SoftTokenAssertionSigner {
    /// Build a signer for relying-party `rp_id`, deriving the origin as
    /// `https://<rp_id>` and tagging assertions with `credential_id`.
    pub fn new(rp_id: impl Into<String>, credential_id: impl Into<Vec<u8>>) -> Self {
        let rp_id = rp_id.into();
        let origin = format!("https://{rp_id}");
        Self {
            rp_id,
            origin,
            credential_id: credential_id.into(),
            sign_count: AtomicU32::new(0),
        }
    }

    /// Override the origin embedded in `clientDataJSON` (e.g. a non-default port
    /// or scheme). The `rp_id` still drives the `rpIdHash`.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = origin.into();
        self
    }

    /// The relying-party id whose SHA-256 is written into `authenticatorData`.
    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    /// The origin embedded into `clientDataJSON`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Serialize the `CollectedClientData` for a `webauthn.get` ceremony
    /// ([WebAuthn §5.8.1][ccd]). The challenge is base64url-encoded without
    /// padding, as the spec requires.
    ///
    /// [ccd]: https://www.w3.org/TR/webauthn-3/#dictionary-client-data
    fn client_data_json(&self, challenge: &[u8]) -> Vec<u8> {
        let obj = serde_json::json!({
            "type": "webauthn.get",
            "challenge": BASE64URL_NOPAD.encode(challenge),
            "origin": self.origin,
            "crossOrigin": false,
        });
        obj.to_string().into_bytes()
    }

    /// Build `authenticatorData` = `rpIdHash || flags || signCount`
    /// ([WebAuthn §6.1][authdata]). `signCount` increments per assertion.
    ///
    /// [authdata]: https://www.w3.org/TR/webauthn-3/#sctn-authenticator-data
    fn authenticator_data(&self) -> Vec<u8> {
        let rp_id_hash = Sha256::digest(self.rp_id.as_bytes());
        let count = self.sign_count.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let mut data = Vec::with_capacity(37);
        data.extend_from_slice(&rp_id_hash);
        data.push(FLAG_USER_PRESENT | FLAG_USER_VERIFIED);
        data.extend_from_slice(&count.to_be_bytes());
        data
    }
}

impl WebAuthnAssertionSigner for SoftTokenAssertionSigner {
    fn assert(
        &self,
        passkey_handle: &[u8],
        challenge: &[u8],
    ) -> Result<WebAuthnAssertion, AuthenticatorError> {
        if passkey_handle.is_empty() {
            return Err(AuthenticatorError::WebAuthn(
                "empty passkey private key".to_string(),
            ));
        }
        if challenge.is_empty() {
            return Err(AuthenticatorError::WebAuthn(
                "empty relying-party challenge".to_string(),
            ));
        }

        // The stored handle is the credential's P-256 private key (PKCS#8 DER).
        let signing_key = SigningKey::from_pkcs8_der(passkey_handle)
            .map_err(|e| AuthenticatorError::WebAuthn(format!("invalid passkey key: {e}")))?;

        let client_data_json = self.client_data_json(challenge);
        let authenticator_data = self.authenticator_data();

        // Signed message = authenticatorData || SHA-256(clientDataJSON)
        // (WebAuthn §6.3.3 step 12 / §7.2 verification).
        let client_data_hash = Sha256::digest(&client_data_json);
        let mut signed = Zeroizing::new(Vec::with_capacity(
            authenticator_data.len() + client_data_hash.len(),
        ));
        signed.extend_from_slice(&authenticator_data);
        signed.extend_from_slice(&client_data_hash);

        let signature: Signature = signing_key.sign(&signed);

        Ok(WebAuthnAssertion {
            signature: signature.to_der().as_bytes().to_vec(),
            authenticator_data,
            client_data_json,
            credential_id: self.credential_id.clone(),
        })
    }
}

/// A freshly minted soft-token credential: the PKCS#8-DER private key to store
/// in the stricter-tier vault (the "passkey handle") plus the SEC1-uncompressed
/// public key a relying party registers and later verifies against.
///
/// This mirrors a CTAP2 `authenticatorMakeCredential`: the authenticator keeps
/// the private key (here, sealed in the vault) and hands the relying party the
/// public key during registration.
pub struct SoftTokenCredential {
    /// The credential's P-256 private key, PKCS#8 DER. Store this as the passkey
    /// handle via [`TwoFactorSeedStore::enroll_raw`](crate::TwoFactorSeedStore::enroll_raw).
    /// Wrapped in [`Zeroizing`] so it is wiped after enrollment.
    pub private_key_pkcs8_der: Zeroizing<Vec<u8>>,
    /// The credential's public key, SEC1 uncompressed (`0x04 || X || Y`). A
    /// relying party stores this at registration and verifies assertions with it.
    pub public_key_sec1: Vec<u8>,
}

impl SoftTokenCredential {
    /// Generate a new ES256 (P-256) credential key pair using the OS RNG.
    pub fn generate() -> Result<Self, AuthenticatorError> {
        use p256::pkcs8::EncodePrivateKey;

        let signing_key = SigningKey::random(&mut rand_core::OsRng);
        let der = signing_key
            .to_pkcs8_der()
            .map_err(|e| AuthenticatorError::WebAuthn(format!("key encode failed: {e}")))?;
        let public_key_sec1 =
            signing_key.verifying_key().to_encoded_point(false).as_bytes().to_vec();
        Ok(Self {
            private_key_pkcs8_der: Zeroizing::new(der.as_bytes().to_vec()),
            public_key_sec1,
        })
    }

    /// Adopt an existing ES256 (P-256) credential from its PKCS#8-DER private
    /// key, deriving the SEC1-uncompressed public key from it.
    ///
    /// This is how a credential created by an *external* authenticator becomes
    /// an AH-managed soft-token credential: the hard-credential enrollment
    /// driver (Credential-Automation M17) lets a CDP virtual authenticator run
    /// the provider's `navigator.credentials.create()` ceremony, exports the
    /// new credential's private key (`WebAuthn.getCredentials`, which returns
    /// it as PKCS#8), and adopts it here before sealing it in the vault.
    ///
    /// The key is validated by decoding it; a key that is not a P-256 PKCS#8
    /// document is refused. The buffer is taken by value in a [`Zeroizing`]
    /// wrapper so the caller's copy is the one that is wiped.
    pub fn from_pkcs8_der(
        private_key_pkcs8_der: Zeroizing<Vec<u8>>,
    ) -> Result<Self, AuthenticatorError> {
        let signing_key = SigningKey::from_pkcs8_der(&private_key_pkcs8_der).map_err(|e| {
            AuthenticatorError::WebAuthn(format!("invalid P-256 PKCS#8 private key: {e}"))
        })?;
        let public_key_sec1 =
            signing_key.verifying_key().to_encoded_point(false).as_bytes().to_vec();
        Ok(Self {
            private_key_pkcs8_der,
            public_key_sec1,
        })
    }
}

/// Construct the default production signer for the relying party `rp_id`,
/// tagging assertions with `credential_id`. This is the signer
/// [`WebAuthnVaultAuthenticator::production`](crate::WebAuthnVaultAuthenticator::production)
/// installs.
pub fn default_production_signer(
    rp_id: impl Into<String>,
    credential_id: impl Into<Vec<u8>>,
) -> SoftTokenAssertionSigner {
    SoftTokenAssertionSigner::new(rp_id, credential_id)
}

/// The default relying-party id used when a deployment does not specify one.
pub fn default_rp_id() -> &'static str {
    DEFAULT_RP_ID
}
