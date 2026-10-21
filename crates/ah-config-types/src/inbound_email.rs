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
//! * `inbound-email.adapter-requests-per-minute` — the front-door rate limit of
//!   one adapter key on that endpoint (default
//!   [`DEFAULT_ADAPTER_REQUESTS_PER_MINUTE`]); requests without a usable
//!   signature header keep the per-client-IP limit.
//!
//! Two more keys govern the login mailboxes users set up through
//! `/api/v1/login-mailboxes` (`Email-Login-Link-Forwarding.md` § "Production
//! Login-Mailbox Entry Point"):
//!
//! * `inbound-email.login-sender-profiles` — deployment-defined sender
//!   profiles ([`LoginSenderProfileConfig`]) a pending login may name, besides
//!   the built-in ones;
//! * `inbound-email.max-login-mailboxes-per-user` — the per-user cap (default
//!   [`DEFAULT_MAX_LOGIN_MAILBOXES_PER_USER`]).
//!
//! Self-hosted deployments may instead (or also) have the server poll a
//! dedicated catch-all mailbox over IMAP: the `[inbound-email.imap]` table
//! ([`InboundEmailImapConfig`]). Its password is a runtime secret
//! (`AH_INBOUND_EMAIL_IMAP_PASSWORD`), never a configuration key.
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

/// Default of `inbound-email.adapter-requests-per-minute`: 3000 requests a
/// minute (50 a second) per adapter key. An Email Worker sends one request per
/// recipient and its subrequests share egress addresses with every other
/// Worker, so a per-key budget far above the per-IP default is needed.
pub const DEFAULT_ADAPTER_REQUESTS_PER_MINUTE: u32 = 3000;

/// Smallest accepted `inbound-email.adapter-requests-per-minute`.
pub const MIN_ADAPTER_REQUESTS_PER_MINUTE: u32 = 1;

/// Largest accepted `inbound-email.adapter-requests-per-minute`.
pub const MAX_ADAPTER_REQUESTS_PER_MINUTE: u32 = 1_000_000;

/// Default of `inbound-email.max-login-mailboxes-per-user`: how many login
/// mailboxes one user may set up. It bounds `inbound_login_addresses`, which
/// has no expiry of its own (`Communication-Channels.md` "Bounded growth").
pub const DEFAULT_MAX_LOGIN_MAILBOXES_PER_USER: u64 = 50;

/// Smallest accepted `inbound-email.max-login-mailboxes-per-user`.
pub const MIN_MAX_LOGIN_MAILBOXES_PER_USER: u64 = 1;

/// Largest accepted `inbound-email.max-login-mailboxes-per-user`.
pub const MAX_MAX_LOGIN_MAILBOXES_PER_USER: u64 = 1000;

/// Default of `inbound-email.imap.poll-interval-seconds`.
pub const DEFAULT_IMAP_POLL_INTERVAL_SECONDS: u64 = 30;

/// Smallest accepted `inbound-email.imap.poll-interval-seconds`.
pub const MIN_IMAP_POLL_INTERVAL_SECONDS: u64 = 5;

/// Largest accepted `inbound-email.imap.poll-interval-seconds` (one hour).
pub const MAX_IMAP_POLL_INTERVAL_SECONDS: u64 = 3600;

/// The header of a message fetched from the IMAP catch-all mailbox that names
/// its original envelope recipient: the routing key of the IMAP source
/// (`Communication-Channels.md` §"Inbound email: agent mailboxes", "IMAP
/// source"). Only the topmost occurrence — the one the receiving provider's
/// final delivery agent prepended last — is read; `To:` and `Cc:` are never
/// used.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
// reason: the variants are header names (Delivered-To, X-Original-To, …),
// which all end in "To"; the suffix is the meaning, not noise.
#[allow(clippy::enum_variant_names)]
pub enum ImapRecipientHeader {
    /// `Delivered-To:` (RFC 9228), stamped by Gmail / Google Workspace and by
    /// most local delivery agents. The default.
    #[default]
    DeliveredTo,
    /// `X-Original-To:`, stamped by Postfix with the recipient before alias or
    /// catch-all rewriting (use it when `Delivered-To` names the catch-all
    /// mailbox itself).
    XOriginalTo,
    /// `Envelope-To:`, stamped by Exim.
    EnvelopeTo,
    /// `X-Forwarded-To:`, stamped by some forwarding services.
    XForwardedTo,
}

impl ImapRecipientHeader {
    /// The header field name, in its conventional spelling.
    pub fn field_name(self) -> &'static str {
        match self {
            Self::DeliveredTo => "Delivered-To",
            Self::XOriginalTo => "X-Original-To",
            Self::EnvelopeTo => "Envelope-To",
            Self::XForwardedTo => "X-Forwarded-To",
        }
    }
}

/// The `[inbound-email.imap]` table: a dedicated catch-all mailbox on the
/// deployment's mail domain that the server polls over IMAP and feeds through
/// the same sender verification and purpose dispatch as the inbound message
/// API.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct InboundEmailImapConfig {
    /// The IMAP server host name.
    ///
    /// Key: `inbound-email.imap.host`
    pub host: String,

    /// The IMAP server port; defaults to 993 with TLS and 143 without.
    ///
    /// Key: `inbound-email.imap.port`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,

    /// Connect with implicit TLS (IMAPS); defaults to `true`. Plaintext is for
    /// a server on the same host or a TLS-terminating local proxy only: the
    /// password and every message cross the connection.
    ///
    /// Key: `inbound-email.imap.tls`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<bool>,

    /// The login user name of the catch-all mailbox.
    ///
    /// Key: `inbound-email.imap.username`
    pub username: String,

    /// The folder to poll; defaults to `INBOX`.
    ///
    /// Key: `inbound-email.imap.mailbox`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,

    /// The header naming each message's original envelope recipient; defaults
    /// to `delivered-to`.
    ///
    /// Key: `inbound-email.imap.recipient-header`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_header: Option<ImapRecipientHeader>,

    /// Seconds between polls; between [`MIN_IMAP_POLL_INTERVAL_SECONDS`] and
    /// [`MAX_IMAP_POLL_INTERVAL_SECONDS`], default
    /// [`DEFAULT_IMAP_POLL_INTERVAL_SECONDS`].
    ///
    /// Key: `inbound-email.imap.poll-interval-seconds`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_interval_seconds: Option<u64>,
}

impl InboundEmailImapConfig {
    /// Whether the connection uses implicit TLS.
    pub fn effective_tls(&self) -> bool {
        self.tls.unwrap_or(true)
    }

    /// The effective port.
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(if self.effective_tls() { 993 } else { 143 })
    }

    /// The effective folder.
    pub fn effective_mailbox(&self) -> &str {
        self.mailbox
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("INBOX")
    }

    /// The effective recipient header.
    pub fn effective_recipient_header(&self) -> ImapRecipientHeader {
        self.recipient_header.unwrap_or_default()
    }

    /// The effective poll interval, validated against its bounds.
    pub fn effective_poll_interval_seconds(&self) -> Result<u64, String> {
        let value = self.poll_interval_seconds.unwrap_or(DEFAULT_IMAP_POLL_INTERVAL_SECONDS);
        if (MIN_IMAP_POLL_INTERVAL_SECONDS..=MAX_IMAP_POLL_INTERVAL_SECONDS).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "inbound-email.imap.poll-interval-seconds must be between \
                 {MIN_IMAP_POLL_INTERVAL_SECONDS} and {MAX_IMAP_POLL_INTERVAL_SECONDS}, got {value}"
            ))
        }
    }

    /// Validate the table: a host and a user name are required.
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("inbound-email.imap.host must not be empty".to_string());
        }
        if self.username.trim().is_empty() {
            return Err("inbound-email.imap.username must not be empty".to_string());
        }
        if self.port == Some(0) {
            return Err("inbound-email.imap.port must not be 0".to_string());
        }
        self.effective_poll_interval_seconds().map(|_| ())
    }
}

/// One `[[inbound-email.login-sender-profiles]]` entry: a deployment-defined
/// login sender profile (`Email-Login-Link-Forwarding.md` § "Production
/// Login-Mailbox Entry Point", "Sender profiles"). A pending login on a login
/// mailbox names a profile, never raw sender domains. The built-in profiles
/// (`claude`, `openai`, `cursor`, `google-forwarding-confirmation`,
/// `yahoo-forwarding-confirmation`, `proton-forwarding-confirmation`) cannot
/// be redefined;
/// `ah_credentials::login_sender_profiles` validates the entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct LoginSenderProfileConfig {
    /// The profile name (lowercase, `[a-z0-9]` joined by single `-`).
    ///
    /// Key: `inbound-email.login-sender-profiles[].name`
    pub name: String,

    /// The authenticated (DKIM signing) sender domains the profile accepts,
    /// matched exactly.
    ///
    /// Key: `inbound-email.login-sender-profiles[].sender-domains`
    pub sender_domains: Vec<String>,

    /// A substring the login mail's subject must contain.
    ///
    /// Key: `inbound-email.login-sender-profiles[].subject-contains`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_contains: Option<String>,
}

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

    /// Requests a minute the front door admits to the inbound message API per
    /// adapter key (identified by a signature header naming a configured,
    /// unrevoked key with a fresh timestamp). Between
    /// [`MIN_ADAPTER_REQUESTS_PER_MINUTE`] and
    /// [`MAX_ADAPTER_REQUESTS_PER_MINUTE`]; defaults to
    /// [`DEFAULT_ADAPTER_REQUESTS_PER_MINUTE`].
    ///
    /// Key: `inbound-email.adapter-requests-per-minute`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter_requests_per_minute: Option<u32>,

    /// A catch-all mailbox the server polls over IMAP (self-hosted). Boxed:
    /// the section travels by value inside the server configuration.
    ///
    /// Key: `inbound-email.imap`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imap: Option<Box<InboundEmailImapConfig>>,

    /// Deployment-defined login sender profiles, added to the built-in ones
    /// (which cannot be redefined). Empty by default.
    ///
    /// Key: `inbound-email.login-sender-profiles`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_sender_profiles: Option<Vec<LoginSenderProfileConfig>>,

    /// How many login mailboxes one user may set up through
    /// `/api/v1/login-mailboxes`. Between
    /// [`MIN_MAX_LOGIN_MAILBOXES_PER_USER`] and
    /// [`MAX_MAX_LOGIN_MAILBOXES_PER_USER`]; defaults to
    /// [`DEFAULT_MAX_LOGIN_MAILBOXES_PER_USER`].
    ///
    /// Key: `inbound-email.max-login-mailboxes-per-user`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_login_mailboxes_per_user: Option<u64>,
}

impl InboundEmailConfig {
    /// The effective `adapter-requests-per-minute`, validated against its
    /// bounds.
    pub fn effective_adapter_requests_per_minute(&self) -> Result<u32, String> {
        let value = self.adapter_requests_per_minute.unwrap_or(DEFAULT_ADAPTER_REQUESTS_PER_MINUTE);
        if (MIN_ADAPTER_REQUESTS_PER_MINUTE..=MAX_ADAPTER_REQUESTS_PER_MINUTE).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "inbound-email.adapter-requests-per-minute must be between \
                 {MIN_ADAPTER_REQUESTS_PER_MINUTE} and {MAX_ADAPTER_REQUESTS_PER_MINUTE}, got {value}"
            ))
        }
    }

    /// The effective `max-login-mailboxes-per-user`, validated against its
    /// bounds.
    pub fn effective_max_login_mailboxes_per_user(&self) -> Result<u64, String> {
        let value = self
            .max_login_mailboxes_per_user
            .unwrap_or(DEFAULT_MAX_LOGIN_MAILBOXES_PER_USER);
        if (MIN_MAX_LOGIN_MAILBOXES_PER_USER..=MAX_MAX_LOGIN_MAILBOXES_PER_USER).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "inbound-email.max-login-mailboxes-per-user must be between \
                 {MIN_MAX_LOGIN_MAILBOXES_PER_USER} and {MAX_MAX_LOGIN_MAILBOXES_PER_USER}, got {value}"
            ))
        }
    }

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
    fn inbound_email_adapter_rate_and_imap_table() {
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({
            "adapter-requests-per-minute": 120,
            "imap": {
                "host": "imap.example.com",
                "username": "catchall@example.com",
                "recipient-header": "x-original-to",
            },
        }))
        .expect("kebab-case keys parse");
        assert_eq!(cfg.effective_adapter_requests_per_minute(), Ok(120));
        let imap = cfg.imap.expect("imap table");
        assert_eq!(imap.validate(), Ok(()));
        assert!(imap.effective_tls());
        assert_eq!(imap.effective_port(), 993);
        assert_eq!(imap.effective_mailbox(), "INBOX");
        assert_eq!(
            imap.effective_recipient_header(),
            ImapRecipientHeader::XOriginalTo
        );
        assert_eq!(
            imap.effective_poll_interval_seconds(),
            Ok(DEFAULT_IMAP_POLL_INTERVAL_SECONDS)
        );

        let plain = InboundEmailImapConfig {
            host: "127.0.0.1".to_string(),
            username: "u".to_string(),
            tls: Some(false),
            poll_interval_seconds: Some(1),
            ..InboundEmailImapConfig::default()
        };
        assert_eq!(plain.effective_port(), 143);
        assert!(plain.validate().is_err(), "a 1 s poll interval is refused");
        assert!(InboundEmailImapConfig::default().validate().is_err());
        assert_eq!(
            InboundEmailConfig::default().effective_adapter_requests_per_minute(),
            Ok(DEFAULT_ADAPTER_REQUESTS_PER_MINUTE)
        );
        let cfg = InboundEmailConfig {
            adapter_requests_per_minute: Some(0),
            ..InboundEmailConfig::default()
        };
        assert!(cfg.effective_adapter_requests_per_minute().is_err());
        assert!(
            serde_json::from_value::<InboundEmailConfig>(serde_json::json!({
                "imap": { "host": "h", "username": "u", "recipient-header": "to" },
            }))
            .is_err(),
            "To: is never a routing header"
        );
    }

    #[test]
    fn inbound_email_login_mailbox_keys() {
        assert_eq!(
            InboundEmailConfig::default().effective_max_login_mailboxes_per_user(),
            Ok(DEFAULT_MAX_LOGIN_MAILBOXES_PER_USER)
        );
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({
            "max-login-mailboxes-per-user": 3,
            "login-sender-profiles": [
                { "name": "acceptance", "sender-domains": ["example.org"],
                  "subject-contains": "Acceptance" },
            ],
        }))
        .expect("kebab-case keys parse");
        assert_eq!(cfg.effective_max_login_mailboxes_per_user(), Ok(3));
        let profiles = cfg.login_sender_profiles.expect("profiles");
        assert_eq!(profiles[0].name, "acceptance");
        assert_eq!(profiles[0].sender_domains, ["example.org"]);
        assert_eq!(profiles[0].subject_contains.as_deref(), Some("Acceptance"));
        for out_of_range in [0, 1001] {
            let cfg = InboundEmailConfig {
                max_login_mailboxes_per_user: Some(out_of_range),
                ..InboundEmailConfig::default()
            };
            assert!(cfg.effective_max_login_mailboxes_per_user().is_err());
        }
        assert!(
            serde_json::from_value::<InboundEmailConfig>(serde_json::json!({
                "login-sender-profiles": [{ "name": "x", "sender_domains": ["a.example"] }],
            }))
            .is_err(),
            "unknown keys in a profile are refused"
        );
    }

    #[test]
    fn inbound_email_config_defaults_to_unconfigured() {
        let cfg: InboundEmailConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(cfg, InboundEmailConfig::default());
        assert!(cfg.mail_domain.is_none() && cfg.address_template.is_none());
    }
}
