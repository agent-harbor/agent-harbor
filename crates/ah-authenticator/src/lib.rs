// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authenticator services for the automation API (Milestone **M10** of the
//! Platform Login & Credential Sync initiative).
//!
//! Refresh flows routinely hit a second factor. Rather than only escalating to
//! a human via the existing `requestHumanAttention` bridge, 2FA is modeled as a
//! **pluggable authenticator service** so competing implementations with
//! different security properties can be swapped in policy-driven order. See
//! `specs/Public/Platform-Login-and-Credential-Sync.md` §
//! "Two-factor / authenticator services in the automation API".
//!
//! # The trait
//!
//! [`AuthenticatorService`] exposes two members:
//!
//! - [`AuthenticatorService::capabilities`] — the [`FactorKind`]s this provider
//!   can satisfy.
//! - [`AuthenticatorService::satisfy`] — produce a [`FactorResponse`] for a
//!   [`FactorChallenge`]. The response is **opaque, single-use, and carries
//!   provenance** (which provider produced it, when, and a one-shot token).
//!
//! # Reference implementations (increasing trust / automation)
//!
//! - [`HumanAttentionAuthenticator`] — wraps the existing
//!   [`request_human_attention`](ah_notification_routing::request_attention::request_human_attention)
//!   bridge (`kind: two_factor`, structured `response_schema`); a human supplies
//!   the code / approval. Highest assurance, lowest automation.
//! - [`TotpVaultAuthenticator`] — computes TOTP codes per **RFC 6238**
//!   (<https://www.rfc-editor.org/rfc/rfc6238>) from a seed stored as a
//!   high-tier vault secret. Fully automatic.
//! - [`WebAuthnVaultAuthenticator`] — performs a WebAuthn assertion using a
//!   stored passkey. The production path
//!   ([`WebAuthnVaultAuthenticator::production`]) installs the default
//!   [`SoftTokenAssertionSigner`], a genuine, relying-party-verifiable ES256
//!   (P-256) software authenticator (M16); a hardware CTAP2 transport is a
//!   drop-in swap behind the same [`WebAuthnAssertionSigner`] trait. Unit tests
//!   inject a deterministic double via [`WebAuthnVaultAuthenticator::new`].
//!
//! # Factor-co-location mitigations
//!
//! Storing the password *and* its TOTP seed in the same automated vault
//! collapses MFA's factor separation. The design mitigates rather than forbids:
//! 2FA seeds live in a **separate, stricter-tier collection**
//! ([`SecretTier::TwoFactor`]) with tighter recipient sets, the system prefers
//! short-lived scoped tokens over a root seed, the collection's unlock can be
//! bound to a hardware path, and — enforced here — **every 2FA-secret
//! decryption emits an audit event** ([`AuditSink`]). The audit row never
//! contains the seed or the derived code.

mod audit;
mod error;
mod factor;
mod human;
mod policy;
mod totp;
mod webauthn;
mod webauthn_soft;

pub use audit::{AuditEvent, AuditSink, NullAuditSink, RecordingAuditSink, SecretTier};
pub use error::AuthenticatorError;
pub use factor::{
    AuthenticatorService, FactorChallenge, FactorKind, FactorProvenance, FactorResponse,
};
pub use human::HumanAttentionAuthenticator;
pub use policy::{AuthenticatorRegistry, TrustLevel};
pub use totp::{TotpAlgorithm, TotpParams, TotpVaultAuthenticator, TwoFactorSeedStore};
pub use webauthn::{WebAuthnAssertion, WebAuthnAssertionSigner, WebAuthnVaultAuthenticator};
pub use webauthn_soft::{
    SoftTokenAssertionSigner, SoftTokenCredential, default_production_signer, default_rp_id,
};
