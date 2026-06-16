// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebAuthn authenticator: produces an assertion over a relying-party challenge
//! using a passkey held in the stricter-tier vault collection.
//!
//! # Hardware vs. double
//!
//! A genuine WebAuthn assertion is produced by an authenticator (a hardware
//! security key, a platform TPM/Secure-Enclave passkey, or a software
//! authenticator such as `webauthn-authenticator-rs`) driven over CTAP2 /
//! the WebAuthn JS API. That transport is hardware- and platform-specific, so —
//! exactly like the M5 passkey-PRF backend's [`PrfEvaluator`] double — the
//! signing step is abstracted behind the [`WebAuthnAssertionSigner`] trait. The
//! authenticator here:
//!
//!   1. decrypts the stored passkey handle from the **stricter-tier**
//!      collection (audited, like every 2FA-secret decryption), then
//!   2. asks the injected signer to produce the assertion over the RP
//!      challenge bound to that handle.
//!
//! Tests inject a deterministic software double so the **store / audit /
//! provenance logic is exercised end to end without hardware**. A production
//! deployment supplies a real CTAP2-backed signer; the in-crate logic is
//! unchanged. This boundary is the documented "verified via double / needs
//! hardware" split for M10.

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

/// A WebAuthn assertion result. `signature` and `authenticator_data` are the
/// bytes a relying party verifies; we carry them base64url-encoded in the
/// opaque [`FactorResponse`] value as a compact JSON blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAuthnAssertion {
    /// The authenticator's signature over `authenticator_data || hash(client_data)`.
    pub signature: Vec<u8>,
    /// The authenticator data (RP id hash, flags, signature counter).
    pub authenticator_data: Vec<u8>,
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
    /// `signer`, auditing through `audit`.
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
            "signature": BASE64URL_NOPAD.encode(&assertion.signature),
        });
        obj.to_string()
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
