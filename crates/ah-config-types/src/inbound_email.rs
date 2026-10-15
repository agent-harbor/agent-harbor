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
//! This crate only carries the raw strings so the schema can validate the
//! section's *shape*; the template grammar is parsed and enforced by
//! `ah_credentials::inbound_address::AddressTemplate::from_config`, which also
//! refuses a section that sets both keys. Neither key has a default: a
//! deployment that sets neither has no inbound mailboxes, rather than silently
//! minting addresses on somebody else's domain.

use serde::{Deserialize, Serialize};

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
    fn inbound_email_config_defaults_to_unconfigured() {
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(cfg, InboundEmailConfig::default());
        assert!(cfg.mail_domain.is_none() && cfg.address_template.is_none());
    }
}
