// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `webhook` capability: an inbound, signature-verified route
//! `POST /extras/{plugin}/webhook` (X2).
//!
//! The host owns the route; `ah-rest-server` mounts a thin handler that delegates
//! the HMAC verification here (keeping the heavy REST crate free of plugin logic,
//! and keeping this logic in a fast, unit-testable crate). The scheme mirrors the
//! existing `ah-bot-manager` adapters (GitHub/GitLab/…): an HMAC-SHA256 digest of
//! the exact raw request body, published as `sha256=<hex>`, compared in constant
//! time. An unsigned or wrong-signature payload is rejected before any plugin sees
//! it (Plugin-Framework.md §"Host Capabilities").

use crate::capabilities::{CallContext, Capability, CapabilityBroker, CapabilityError};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The header carrying the `sha256=<hex>` signature for a plugin webhook.
pub const WEBHOOK_SIGNATURE_HEADER: &str = "X-AH-Plugin-Signature-256";

/// Why an inbound webhook was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebhookError {
    /// The plugin was not granted (or not enabled for the tenant of) the webhook
    /// capability.
    #[error("webhook capability denied: {0}")]
    Denied(#[from] CapabilityError),
    /// The signature header was absent.
    #[error("missing signature header")]
    MissingSignature,
    /// The signature header did not begin with `sha256=`.
    #[error("signature header missing sha256= prefix")]
    MissingVersionPrefix,
    /// The hex payload was malformed or the wrong length.
    #[error("signature is malformed (not hex / wrong length)")]
    Malformed,
    /// HMAC mismatch — body tampering or wrong secret.
    #[error("signature mismatch")]
    Mismatch,
}

/// Verify an inbound plugin webhook. The plugin must hold the `webhook`
/// capability for the calling tenant, and `signature_header` must be a valid
/// HMAC-SHA256 of `body` under `secret`.
///
/// Returns `Ok(())` only when the capability is granted **and** the signature
/// verifies — so an unsigned payload can never reach a plugin.
pub fn verify_webhook(
    broker: &CapabilityBroker,
    ctx: &CallContext,
    secret: &[u8],
    body: &[u8],
    signature_header: Option<&str>,
) -> Result<(), WebhookError> {
    broker.authorize(ctx, &Capability::Webhook)?;
    let header = signature_header.ok_or(WebhookError::MissingSignature)?;
    verify_signature(secret, body, header)
}

/// Pure HMAC-SHA256 verification of `sha256=<hex>` over `body`. Split out so it
/// is testable without a broker and reusable by the thin REST handler.
pub fn verify_signature(
    secret: &[u8],
    body: &[u8],
    signature_header: &str,
) -> Result<(), WebhookError> {
    let hex_part = signature_header
        .strip_prefix("sha256=")
        .ok_or(WebhookError::MissingVersionPrefix)?;
    let expected = hex::decode(hex_part).map_err(|_| WebhookError::Malformed)?;
    if expected.len() != 32 {
        return Err(WebhookError::Malformed);
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(body);
    mac.verify_slice(&expected).map_err(|_| WebhookError::Mismatch)
}

/// Compute the canonical `sha256=<hex>` signature for `(secret, body)`. A test
/// helper (and what a legitimate sender computes).
pub fn compute_signature(secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::TenantId;
    use serde_json::json;

    #[test]
    fn rejects_unsigned_and_tampered_accepts_valid() {
        let mut broker = CapabilityBroker::new();
        broker.install_from_manifest(TenantId::new("t1"), "github", &json!({ "webhook": true }));
        let ctx = CallContext::new(TenantId::new("t1"), "github");
        let secret = b"whsec";
        let body = br#"{"action":"opened"}"#;
        let sig = compute_signature(secret, body);

        assert!(verify_webhook(&broker, &ctx, secret, body, Some(&sig)).is_ok());
        assert_eq!(
            verify_webhook(&broker, &ctx, secret, body, None),
            Err(WebhookError::MissingSignature)
        );
        let tampered = br#"{"action":"closed"}"#;
        assert_eq!(
            verify_webhook(&broker, &ctx, secret, tampered, Some(&sig)),
            Err(WebhookError::Mismatch)
        );
    }
}
