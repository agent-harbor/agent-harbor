// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebAuthn authenticator: produces an assertion over a relying-party challenge
//! using a passkey held in the stricter-tier vault collection.
//!
//! # Signers: production soft-token vs. unit-test double
//!
//! A genuine WebAuthn assertion is produced by an authenticator (a hardware
//! security key, a platform TPM/Secure-Enclave passkey, or a software
//! authenticator) driven over CTAP2 / the WebAuthn JS API. That transport is
//! hardware- and platform-specific, so the signing step is abstracted behind
//! the [`WebAuthnAssertionSigner`] trait. The authenticator here:
//!
//!   1. decrypts the stored passkey handle from the **stricter-tier**
//!      collection (audited, like every 2FA-secret decryption), then
//!   2. asks the injected signer to produce the assertion over the RP
//!      challenge bound to that handle.
//!
//! Two signers ship:
//!
//! - [`SoftTokenAssertionSigner`] (**M16, the production default**) — a software
//!   authenticator that produces a *real, relying-party-verifiable* WebAuthn
//!   assertion. The decrypted passkey handle is the credential's ES256 (P-256)
//!   private key (PKCS#8 DER); the signer builds `authenticatorData` and
//!   `clientDataJSON` per the spec and signs `authenticatorData ||
//!   SHA-256(clientDataJSON)` with ECDSA-P256, exactly as
//!   [WebAuthn §6.3.3 "The authenticatorGetAssertion Operation"][get] /
//!   [§7.2 "Verifying an Authentication Assertion"][verify] prescribe. This is
//!   the *verifiable software realization* of a CTAP2 authenticator: a hardware
//!   CTAP2/USB-HID transport is the remaining swap behind the same trait, with
//!   the in-crate store/audit/provenance logic unchanged.
//! - A deterministic double used by the M10 unit tests so the **store / audit /
//!   provenance logic is exercised end to end without any signing primitive**.
//!
//! [get]: https://www.w3.org/TR/webauthn-3/#sctn-op-get-assertion
//! [verify]: https://www.w3.org/TR/webauthn-3/#sctn-verifying-assertion

use crate::audit::{AuditEvent, AuditSink};
use crate::error::AuthenticatorError;
use crate::factor::{
    AuthenticatorService, FactorChallenge, FactorKind, FactorProvenance, FactorResponse,
};
use crate::totp::TwoFactorSeedStore;
use async_trait::async_trait;
use chrono::Utc;
use data_encoding::BASE64URL_NOPAD;
use uuid::Uuid;

const PROVIDER_ID: &str = "webauthn-vault";

/// A WebAuthn assertion result. A relying party verifies `signature` over
/// `authenticator_data || SHA-256(client_data_json)`
/// ([WebAuthn §7.2](https://www.w3.org/TR/webauthn-3/#sctn-verifying-assertion)).
/// We carry the fields base64url-encoded in the opaque [`FactorResponse`] value
/// as a compact JSON blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAuthnAssertion {
    /// The authenticator's signature over `authenticator_data || SHA-256(client_data_json)`.
    pub signature: Vec<u8>,
    /// The authenticator data (RP id hash, flags, signature counter).
    pub authenticator_data: Vec<u8>,
    /// The serialized `CollectedClientData` (`type`/`challenge`/`origin`). A
    /// relying party recomputes its SHA-256 to reconstruct the signed message
    /// and checks the embedded challenge / origin. Empty for the legacy double,
    /// which does not model client data.
    pub client_data_json: Vec<u8>,
    /// The credential id the assertion was produced with.
    pub credential_id: Vec<u8>,
}

/// Trait the transport layer implements to produce a genuine WebAuthn
/// assertion. Tests inject a deterministic software double; production supplies
/// a CTAP2 / platform-authenticator driver.
///
/// `passkey_handle` is the decrypted private credential material from the
/// stricter-tier store; `challenge` is the relying-party challenge to sign.
pub trait WebAuthnAssertionSigner: Send + Sync {
    /// Produce an assertion for `challenge` using `passkey_handle`. Returns
    /// [`AuthenticatorError::WebAuthn`] when no authenticator is available.
    fn assert(
        &self,
        passkey_handle: &[u8],
        challenge: &[u8],
    ) -> Result<WebAuthnAssertion, AuthenticatorError>;
}

/// The WebAuthn authenticator: reads a stricter-tier passkey handle and drives
/// an assertion, auditing the decryption.
pub struct WebAuthnVaultAuthenticator<A: AuditSink, S: WebAuthnAssertionSigner> {
    store: TwoFactorSeedStore,
    signer: S,
    audit: A,
    capabilities: Vec<FactorKind>,
}

impl<A: AuditSink, S: WebAuthnAssertionSigner> WebAuthnVaultAuthenticator<A, S> {
    /// Build the authenticator over the stricter-tier `store`, signing through
    /// `signer`, auditing through `audit`. Production deployments use
    /// [`WebAuthnVaultAuthenticator::production`] to install the default
    /// [`SoftTokenAssertionSigner`](crate::SoftTokenAssertionSigner); unit tests
    /// inject a deterministic double here.
    pub fn new(store: TwoFactorSeedStore, signer: S, audit: A) -> Self {
        Self {
            store,
            signer,
            audit,
            capabilities: vec![FactorKind::WebAuthn],
        }
    }

    /// Borrow the passkey store (e.g. to enroll a passkey handle via
    /// [`TwoFactorSeedStore::enroll_raw`]).
    pub fn store(&self) -> &TwoFactorSeedStore {
        &self.store
    }

    /// Borrow the audit sink (e.g. to inspect recorded events in tests).
    pub fn audit_sink(&self) -> &A {
        &self.audit
    }

    /// Encode an assertion into the opaque single-use response value (a compact
    /// JSON object with base64url fields).
    fn encode_assertion(assertion: &WebAuthnAssertion) -> String {
        let obj = serde_json::json!({
            "credentialId": BASE64URL_NOPAD.encode(&assertion.credential_id),
            "authenticatorData": BASE64URL_NOPAD.encode(&assertion.authenticator_data),
            "clientDataJSON": BASE64URL_NOPAD.encode(&assertion.client_data_json),
            "signature": BASE64URL_NOPAD.encode(&assertion.signature),
        });
        obj.to_string()
    }
}

impl<A: AuditSink> WebAuthnVaultAuthenticator<A, crate::webauthn_soft::SoftTokenAssertionSigner> {
    /// Build the **production** authenticator: the default
    /// [`SoftTokenAssertionSigner`](crate::SoftTokenAssertionSigner) (a genuine,
    /// relying-party-verifiable ES256 soft-token) over the stricter-tier
    /// `store`, for relying party `rp_id` and credential `credential_id`.
    ///
    /// This is the M16 production wiring. Unit tests still inject a
    /// deterministic double via [`WebAuthnVaultAuthenticator::new`].
    pub fn production(
        store: TwoFactorSeedStore,
        rp_id: impl Into<String>,
        credential_id: impl Into<Vec<u8>>,
        audit: A,
    ) -> Self {
        Self::new(
            store,
            crate::webauthn_soft::SoftTokenAssertionSigner::new(rp_id, credential_id),
            audit,
        )
    }
}

#[async_trait]
impl<A: AuditSink, S: WebAuthnAssertionSigner> AuthenticatorService
    for WebAuthnVaultAuthenticator<A, S>
{
    fn provider_id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self) -> &[FactorKind] {
        &self.capabilities
    }

    async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> Result<FactorResponse, AuthenticatorError> {
        if challenge.kind != FactorKind::WebAuthn {
            return Err(AuthenticatorError::UnsupportedFactor {
                requested: challenge.kind,
                available: self.capabilities.clone(),
            });
        }
        if challenge.account.is_empty() {
            return Err(AuthenticatorError::InvalidChallenge("empty account"));
        }
        if challenge.webauthn_challenge.is_empty() {
            return Err(AuthenticatorError::InvalidChallenge(
                "missing webauthn challenge bytes",
            ));
        }

        let response_id = Uuid::now_v7();

        // --- the single decryption point -------------------------------------
        let handle = self.store.decrypt_secret(&challenge.account)?;
        // MANDATORY AUDIT: decrypting the stored passkey is a 2FA-secret read.
        self.audit.record(AuditEvent::secret_decrypted(
            PROVIDER_ID,
            FactorKind::WebAuthn,
            &challenge.account,
            response_id,
        ));

        let assertion = self.signer.assert(&handle, &challenge.webauthn_challenge)?;
        drop(handle);

        let provenance = FactorProvenance {
            provider: PROVIDER_ID.to_string(),
            kind: FactorKind::WebAuthn,
            response_id,
            issued_at: Utc::now(),
            // The assertion is bound to the RP challenge, not a clock.
            valid_until: None,
        };
        Ok(FactorResponse::new(
            Self::encode_assertion(&assertion),
            provenance,
        ))
    }
}
