// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`AuthenticatorService`] trait and its challenge / response value types.

use crate::error::AuthenticatorError;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// The kinds of second factor a challenge may demand and a provider may satisfy.
///
/// Mirrors the discriminator sketched in the spec
/// (`Totp | WebAuthn | PushApproval | RecoveryCode | Sms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactorKind {
    /// Time-based one-time password (RFC 6238).
    Totp,
    /// WebAuthn assertion (passkey / hardware security key).
    WebAuthn,
    /// Out-of-band push approval (e.g. Duo, Okta Verify).
    PushApproval,
    /// A single-use recovery / backup code.
    RecoveryCode,
    /// SMS one-time code.
    Sms,
}

/// A second-factor challenge issued by a refresh / login flow.
///
/// The `provider_hint` is non-secret context (the provider name the upstream
/// site displays, the masked phone number, ...) used to render a human prompt
/// or pick a TOTP profile. It must never carry the seed itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorChallenge {
    /// What kind of factor is being demanded.
    pub kind: FactorKind,
    /// The account the factor is being satisfied for (registry key,
    /// `account/agent`). Used to locate the stricter-tier seed and as an audit
    /// dimension.
    pub account: String,
    /// Optional non-secret hint shown to the operator / used to pick a profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_hint: Option<String>,
    /// For WebAuthn: the relying-party challenge bytes the authenticator must
    /// sign. Empty for non-WebAuthn kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "hex_bytes")]
    pub webauthn_challenge: Vec<u8>,
}

impl FactorChallenge {
    /// Build a TOTP challenge for `account`.
    pub fn totp(account: impl Into<String>) -> Self {
        Self {
            kind: FactorKind::Totp,
            account: account.into(),
            provider_hint: None,
            webauthn_challenge: Vec::new(),
        }
    }

    /// Build a WebAuthn challenge for `account` over the relying-party
    /// `challenge` bytes.
    pub fn webauthn(account: impl Into<String>, challenge: Vec<u8>) -> Self {
        Self {
            kind: FactorKind::WebAuthn,
            account: account.into(),
            provider_hint: None,
            webauthn_challenge: challenge,
        }
    }

    /// Build a challenge that escalates to a human for `account`.
    pub fn human(kind: FactorKind, account: impl Into<String>) -> Self {
        Self {
            kind,
            account: account.into(),
            provider_hint: None,
            webauthn_challenge: Vec::new(),
        }
    }
}

/// Provenance for a [`FactorResponse`]: which provider produced it, when, and a
/// unique id so a downstream consumer can detect replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorProvenance {
    /// Stable id of the provider that produced the response (e.g.
    /// `"totp-vault"`, `"human-attention"`, `"webauthn-vault"`).
    pub provider: String,
    /// The factor kind that was satisfied.
    pub kind: FactorKind,
    /// Unique id of this response (replay-detection / audit correlation).
    pub response_id: Uuid,
    /// When the response was produced.
    pub issued_at: DateTime<Utc>,
    /// For time-bound factors (TOTP), the wall-clock instant after which the
    /// produced value is no longer valid. `None` for factors without an
    /// intrinsic validity window (e.g. a WebAuthn assertion is bound to the RP
    /// challenge, not to a clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<DateTime<Utc>>,
}

/// An opaque, **single-use** second-factor response.
///
/// The value (TOTP code, recovery code, WebAuthn assertion bytes) is private:
/// callers retrieve it exactly once via [`FactorResponse::take_value`], which
/// flips a one-shot latch so a second read fails. This enforces the spec's
/// "opaque, single-use credential plus provenance" contract at the type level
/// and prevents an accidental double-submit of the same factor.
#[derive(Debug)]
pub struct FactorResponse {
    value: String,
    provenance: FactorProvenance,
    consumed: AtomicBool,
}

impl FactorResponse {
    /// Construct a response carrying `value` with the given `provenance`.
    pub fn new(value: String, provenance: FactorProvenance) -> Self {
        Self {
            value,
            provenance,
            consumed: AtomicBool::new(false),
        }
    }

    /// Provenance metadata — always readable (it carries no secret material).
    pub fn provenance(&self) -> &FactorProvenance {
        &self.provenance
    }

    /// Whether the response value has already been consumed.
    pub fn is_consumed(&self) -> bool {
        self.consumed.load(Ordering::SeqCst)
    }

    /// Take the response value, consuming the single-use latch. Returns `None`
    /// on any subsequent call (single-use enforcement).
    pub fn take_value(&self) -> Option<String> {
        // Atomically flip false -> true; only the first caller wins.
        if self
            .consumed
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            Some(self.value.clone())
        } else {
            None
        }
    }

    /// Whether `now` is still within the response's validity window. A response
    /// with no `valid_until` is always considered fresh (validity is bound by
    /// other means, e.g. the WebAuthn RP challenge).
    pub fn is_valid_at(&self, now: DateTime<Utc>) -> bool {
        match self.provenance.valid_until {
            Some(until) => now <= until,
            None => true,
        }
    }
}

/// A source of second-factor responses available to an automation session.
///
/// Multiple implementations may be registered; selection is policy-driven (see
/// [`AuthenticatorRegistry`](crate::AuthenticatorRegistry)).
#[async_trait]
pub trait AuthenticatorService: Send + Sync {
    /// Stable provider id, recorded in [`FactorProvenance::provider`] and used
    /// for audit attribution.
    fn provider_id(&self) -> &str;

    /// What kinds of challenges this provider can satisfy.
    fn capabilities(&self) -> &[FactorKind];

    /// Produce a response to a challenge (e.g. a TOTP code, a WebAuthn
    /// assertion). Returns an opaque, single-use credential plus provenance.
    async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> Result<FactorResponse, AuthenticatorError>;

    /// Whether this provider advertises `kind`.
    fn supports(&self, kind: FactorKind) -> bool {
        self.capabilities().contains(&kind)
    }
}

/// Hex (de)serialization for the WebAuthn challenge byte field, so a
/// `FactorChallenge` round-trips through JSON without binary blobs.
mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&data_encoding::HEXLOWER.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        data_encoding::HEXLOWER.decode(s.as_bytes()).map_err(serde::de::Error::custom)
    }
}
