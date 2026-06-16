// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory audit of 2FA-secret decryptions.
//!
//! The design requires that **every** read / decryption of a 2FA secret emit an
//! audit event. This mirrors the vault-metadata audit pattern (`audit_events`
//! in `ah-vault-sync`): the row records *that* a secret was decrypted, by which
//! provider, for which account, at what time — and **never the seed or the
//! derived code**. The [`AuditEvent`] type has no field that can hold the
//! plaintext, so the exclusion is structural rather than a redaction step that
//! could be forgotten.

use crate::factor::FactorKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use uuid::Uuid;

/// Storage tier a secret lives in. 2FA seeds and passkeys live in the
/// stricter-tier [`SecretTier::TwoFactor`] collection — separate from the
/// general credential collection — with tighter recipient sets and a
/// hardware-bindable unlock (the factor-co-location mitigation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretTier {
    /// The general credential collection (passwords, tokens).
    Credential,
    /// The stricter-tier two-factor collection (TOTP seeds, passkeys).
    TwoFactor,
}

/// A structurally-secret-free audit row emitted on every 2FA-secret decryption.
///
/// There is no field on this struct that can carry the seed, the derived code,
/// or the assertion bytes — only non-secret metadata. Serializing or logging an
/// [`AuditEvent`] can therefore never leak a factor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    /// Unique id of this audit row.
    pub id: Uuid,
    /// Always `"two_factor_secret_decrypted"` — the audited action.
    pub action: String,
    /// Which provider performed the decryption (e.g. `"totp-vault"`).
    pub provider: String,
    /// The factor kind whose secret was decrypted.
    pub kind: FactorKind,
    /// The storage tier the secret was read from (always
    /// [`SecretTier::TwoFactor`] for 2FA secrets).
    pub tier: SecretTier,
    /// The account the secret belongs to (a non-secret registry key).
    pub account: String,
    /// Correlates with [`FactorProvenance::response_id`](crate::FactorProvenance::response_id)
    /// of the response the decryption produced, so an auditor can tie the
    /// decryption to the factor it minted.
    pub response_id: Uuid,
    /// When the decryption happened.
    pub at: DateTime<Utc>,
}

impl AuditEvent {
    /// Construct a `two_factor_secret_decrypted` event. The constructor accepts
    /// only non-secret dimensions, so a caller cannot accidentally route a seed
    /// into the row.
    pub fn secret_decrypted(
        provider: impl Into<String>,
        kind: FactorKind,
        account: impl Into<String>,
        response_id: Uuid,
    ) -> Self {
        Self {
            id: Uuid::now_v7(),
            action: "two_factor_secret_decrypted".to_string(),
            provider: provider.into(),
            kind,
            tier: SecretTier::TwoFactor,
            account: account.into(),
            response_id,
            at: Utc::now(),
        }
    }
}

/// Sink the authenticators write audit events to. The real platform binds this
/// to the `audit_events` table; tests bind it to [`RecordingAuditSink`].
pub trait AuditSink: Send + Sync {
    /// Record one audit event. Implementations must be append-only and must not
    /// drop events silently — a failure to audit must surface so a 2FA
    /// decryption is never unaudited.
    fn record(&self, event: AuditEvent);
}

/// A no-op sink. Provided for completeness; production code must use a real
/// sink so the mandatory-audit invariant holds.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullAuditSink;

impl AuditSink for NullAuditSink {
    fn record(&self, _event: AuditEvent) {}
}

/// An in-memory recording sink used by tests to assert exactly which audit rows
/// were written.
#[derive(Debug, Default)]
pub struct RecordingAuditSink {
    events: Mutex<Vec<AuditEvent>>,
}

impl RecordingAuditSink {
    /// A fresh empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all recorded events, in insertion order.
    pub fn events(&self) -> Vec<AuditEvent> {
        self.events.lock().expect("audit sink mutex poisoned").clone()
    }

    /// Number of events recorded so far.
    pub fn len(&self) -> usize {
        self.events.lock().expect("audit sink mutex poisoned").len()
    }

    /// Whether no events have been recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl AuditSink for RecordingAuditSink {
    fn record(&self, event: AuditEvent) {
        self.events.lock().expect("audit sink mutex poisoned").push(event);
    }
}
