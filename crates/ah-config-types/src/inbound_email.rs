// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound-email (agent mailbox) configuration — the `[inbound-email]` section.
//!
//! Agents receive mail at addresses Agent Harbor owns, shaped
//! `{user-slug}.{purpose}@{mail-domain}` (`Communication-Channels.md`
//! §"Inbound email: agent mailboxes"). A deployment chooses where those
//! addresses live with exactly one of two keys:
//!
//! * `inbound-email.mail-domain` — the dedicated mail domain; addresses take the
//!   default `{slug}.{purpose}@<mail-domain>` shape. The hosted platform sets this
//!   to `mail.agent-harbor.com`.
//! * `inbound-email.address-template` — a full address template for self-hosted
//!   deployments: `"{slug}.{purpose}@ah.example.com"`, the slug-less
//!   single-user form `"{purpose}@ah.example.com"`, or plus-addressing on an
//!   existing mailbox `"agents+{slug}.{purpose}@example.com"`.
//!
//! Two further keys tune the server's provider-neutral inbound message API
//! (`POST /api/v1/inbound-email/messages`, `Communication-Channels.md`
//! §"The inbound message API"):
//!
//! * `inbound-email.max-message-bytes` — the largest raw message the API
//!   accepts (default [`DEFAULT_MAX_MESSAGE_BYTES`], 25 MiB, the maximum
//!   message size of Cloudflare Email Routing); larger requests are answered
//!   `413`.
//! * `inbound-email.signature-window-seconds` — how far a request's signature
//!   timestamp may be from the server clock (default
//!   [`DEFAULT_SIGNATURE_WINDOW_SECONDS`], five minutes).
//!
//! This crate only carries the raw values so the schema can validate the
//! section's *shape*; the template grammar is parsed and enforced by
//! `ah_credentials::inbound_address::AddressTemplate::from_config`, which also
//! refuses a section that sets both keys. Neither key has a default: a
//! deployment that sets neither has no inbound mailboxes, rather than silently
//! minting addresses on somebody else's domain.

use serde::{Deserialize, Serialize};

/// Default of `inbound-email.max-message-bytes`: 25 MiB, the largest message
/// Cloudflare Email Routing delivers
/// (<https://developers.cloudflare.com/email-routing/limits/>).
pub const DEFAULT_MAX_MESSAGE_BYTES: u64 = 25 * 1024 * 1024;

/// Smallest accepted `inbound-email.max-message-bytes` (64 KiB).
pub const MIN_MAX_MESSAGE_BYTES: u64 = 64 * 1024;

/// Largest accepted `inbound-email.max-message-bytes` (100 MiB). The API holds
/// one message in memory while it verifies it.
pub const MAX_MAX_MESSAGE_BYTES: u64 = 100 * 1024 * 1024;

/// Default of `inbound-email.signature-window-seconds`: five minutes.
pub const DEFAULT_SIGNATURE_WINDOW_SECONDS: u64 = 300;

/// Smallest accepted `inbound-email.signature-window-seconds`.
pub const MIN_SIGNATURE_WINDOW_SECONDS: u64 = 30;

/// Largest accepted `inbound-email.signature-window-seconds` (one hour).
pub const MAX_SIGNATURE_WINDOW_SECONDS: u64 = 3600;

/// The `[inbound-email]` configuration section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct InboundEmailConfig {
    /// The deployment's dedicated inbound mail domain (e.g.
    /// `mail.agent-harbor.com`). Shorthand for the address template
    /// `{slug}.{purpose}@<mail-domain>`. Mutually exclusive with
    /// [`Self::address_template`].
    ///
    /// Key: `inbound-email.mail-domain`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mail_domain: Option<String>,

    /// A full inbound address template for self-hosted deployments, using the
    /// `{slug}` and `{purpose}` placeholders (e.g.
    /// `"agents+{slug}.{purpose}@example.com"`). Mutually exclusive with
    /// [`Self::mail_domain`].
    ///
    /// Key: `inbound-email.address-template`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address_template: Option<String>,

    /// The largest raw message, in bytes, the inbound message API accepts;
    /// larger requests are answered `413`. Between [`MIN_MAX_MESSAGE_BYTES`]
    /// and [`MAX_MAX_MESSAGE_BYTES`]; defaults to [`DEFAULT_MAX_MESSAGE_BYTES`].
    ///
    /// Key: `inbound-email.max-message-bytes`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_message_bytes: Option<u64>,

    /// How many seconds an inbound message API signature timestamp may differ
    /// from the server clock, in either direction. Between
    /// [`MIN_SIGNATURE_WINDOW_SECONDS`] and [`MAX_SIGNATURE_WINDOW_SECONDS`];
    /// defaults to [`DEFAULT_SIGNATURE_WINDOW_SECONDS`].
    ///
    /// Key: `inbound-email.signature-window-seconds`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_window_seconds: Option<u64>,
}

impl InboundEmailConfig {
    /// The effective `max-message-bytes`, validated against its bounds.
    pub fn effective_max_message_bytes(&self) -> Result<u64, String> {
        let value = self.max_message_bytes.unwrap_or(DEFAULT_MAX_MESSAGE_BYTES);
        if (MIN_MAX_MESSAGE_BYTES..=MAX_MAX_MESSAGE_BYTES).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "inbound-email.max-message-bytes must be between {MIN_MAX_MESSAGE_BYTES} and \
                 {MAX_MAX_MESSAGE_BYTES}, got {value}"
            ))
        }
    }

    /// The effective `signature-window-seconds`, validated against its bounds.
    pub fn effective_signature_window_seconds(&self) -> Result<u64, String> {
        let value = self.signature_window_seconds.unwrap_or(DEFAULT_SIGNATURE_WINDOW_SECONDS);
        if (MIN_SIGNATURE_WINDOW_SECONDS..=MAX_SIGNATURE_WINDOW_SECONDS).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "inbound-email.signature-window-seconds must be between \
                 {MIN_SIGNATURE_WINDOW_SECONDS} and {MAX_SIGNATURE_WINDOW_SECONDS}, got {value}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbound_email_config_kebab_case_keys() {
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({
            "mail-domain": "mail.example.com",
            "address-template": "{purpose}@ah.example.com",
        }))
        .expect("kebab-case keys parse");
        assert_eq!(cfg.mail_domain.as_deref(), Some("mail.example.com"));
        assert_eq!(
            cfg.address_template.as_deref(),
            Some("{purpose}@ah.example.com")
        );
    }

    #[test]
    fn inbound_email_config_rejects_unknown_keys() {
        let err = serde_json::from_value::<InboundEmailConfig>(serde_json::json!({
            "mail_domain": "mail.example.com",
        }))
        .expect_err("snake_case spelling is an unknown key");
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[test]
    fn inbound_email_api_limits_default_and_validate() {
        let cfg = InboundEmailConfig::default();
        assert_eq!(
            cfg.effective_max_message_bytes(),
            Ok(DEFAULT_MAX_MESSAGE_BYTES)
        );
        assert_eq!(
            cfg.effective_signature_window_seconds(),
            Ok(DEFAULT_SIGNATURE_WINDOW_SECONDS)
        );
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({
            "max-message-bytes": 1024,
            "signature-window-seconds": 7200,
        }))
        .expect("kebab-case keys parse");
        assert!(cfg.effective_max_message_bytes().is_err());
        assert!(cfg.effective_signature_window_seconds().is_err());
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({
            "max-message-bytes": 1_048_576,
            "signature-window-seconds": 60,
        }))
        .expect("kebab-case keys parse");
        assert_eq!(cfg.effective_max_message_bytes(), Ok(1_048_576));
        assert_eq!(cfg.effective_signature_window_seconds(), Ok(60));
    }

    #[test]
    fn inbound_email_config_defaults_to_unconfigured() {
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(cfg, InboundEmailConfig::default());
        assert!(cfg.mail_domain.is_none() && cfg.address_template.is_none());
    }
}
