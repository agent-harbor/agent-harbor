// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Login mailboxes: the owner-scoped `/api/v1/login-mailboxes` routes
//! (`specs/Email-Login-Link-Forwarding.md` § "Production Login-Mailbox Entry
//! Point"; Inbound Email M3B).
//!
//! A login mailbox is one credential account of one user: a secret
//! `login-<token>` inbound address the user's mail provider forwards that
//! account's login mail to. The address is returned only by
//! [`LoginMailboxAddressResponse`] (setup and rotate) and the link or code
//! only by [`TakePendingLoginResponse`]; the `Debug` output of both redacts
//! them.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// `POST /api/v1/login-mailboxes`: set up the login mailbox of one account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateLoginMailboxRequest {
    /// The registry account name (1-64 characters, `[A-Za-z0-9]` joined by
    /// single `-` or `_`).
    pub account: String,
    /// The user slug of the address. Defaults to the account name lowercased
    /// with `_` mapped to `-`; ignored under a slug-less address template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// The channel state the mailbox starts in: `active` (the default; a
    /// manual or playbook registration) or `pending-verification` (a Tier-2
    /// registration, which consumes no login mail until the scope and
    /// delivery gate activates it; `specs/Email-Login-Link-Forwarding.md`
    /// § 5, "Activation").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_state: Option<String>,
}

/// The answer of setup (`201`) and rotate (`200`): the only responses that
/// carry the address.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LoginMailboxAddressResponse {
    /// The account.
    pub account: String,
    /// The user slug in the address (`null` under a slug-less template).
    pub slug: Option<String>,
    /// The inbound address to forward the account's login mail to. Shown
    /// once: the server keeps only the SHA-256 of its token.
    pub address: String,
    /// When this address was registered.
    pub registered_at: DateTime<Utc>,
}

impl std::fmt::Debug for LoginMailboxAddressResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginMailboxAddressResponse")
            .field("account", &self.account)
            .field("slug", &self.slug)
            .field("address", &"<redacted>")
            .field("registered_at", &self.registered_at)
            .finish()
    }
}

/// The open pending login of a mailbox, as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingLoginSummary {
    /// The login's nonce.
    pub nonce: Uuid,
    /// The sender profile it was opened with.
    pub profile: Option<String>,
    /// When its window ends.
    pub expires_at: DateTime<Utc>,
}

/// One login mailbox, metadata only (`GET`): never an address or token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LoginMailboxView {
    /// The account.
    pub account: String,
    /// The user slug in the address.
    pub slug: Option<String>,
    /// When the mailbox was set up.
    pub registered_at: DateTime<Utc>,
    /// When its address was last rotated.
    pub rotated_at: Option<DateTime<Utc>>,
    /// The open pending login, if any.
    pub pending_login: Option<PendingLoginSummary>,
    /// `active` or `pending-verification` (Tier 2, until activated).
    #[serde(default = "default_channel_state")]
    pub channel_state: String,
    /// When a Tier-2 mailbox was activated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activated_at: Option<DateTime<Utc>>,
}

fn default_channel_state() -> String {
    "active".to_string()
}

/// `POST /api/v1/login-mailboxes/{account}/pending-logins`: open a pending
/// login. Names a sender profile, never sender domains.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenPendingLoginRequest {
    /// A built-in (`claude`, `openai`, `cursor`,
    /// `google-forwarding-confirmation`, `yahoo-forwarding-confirmation`,
    /// `proton-forwarding-confirmation`) or deployment-defined sender profile.
    pub profile: String,
    /// The login's window in seconds, 60 to 900; default 300.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    /// `login` (the default) or `probe`: the Tier-2 gate's positive delivery
    /// probe, whose link or code the take wipes and never returns. On a
    /// mailbox in `pending-verification` a `login` with a login profile is
    /// refused (`409 channel-not-active`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// With `profile` `custom-forwarding-confirmation` only: the sender
    /// domain of a Tier-2 setup's forwarding confirmation. Refused when it
    /// equals, contains or is contained in a login sender domain or the
    /// deployment's mail domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_sender_domain: Option<String>,
}

/// The answer of opening a pending login (`201`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OpenPendingLoginResponse {
    /// The login's nonce.
    pub nonce: Uuid,
    /// The sender profile.
    pub profile: String,
    /// The authenticated sender domains the login accepts.
    pub sender_domains: Vec<String>,
    /// When its window ends.
    pub expires_at: DateTime<Utc>,
}

/// The answer of a successful take (`200`): the one-time material of the
/// forwarded login mail. The login is consumed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TakePendingLoginResponse {
    /// The consumed login's nonce.
    pub nonce: Uuid,
    /// The authenticated sender domain of the mail.
    pub sender_domain: String,
    /// The one-time login link, when the mail carried one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The one-time code, when the mail carried one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// When the login was consumed.
    pub consumed_at: DateTime<Utc>,
}

impl std::fmt::Debug for TakePendingLoginResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakePendingLoginResponse")
            .field("nonce", &self.nonce)
            .field("sender_domain", &self.sender_domain)
            .field("link", &self.link.as_ref().map(|_| "<redacted>"))
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("consumed_at", &self.consumed_at)
            .finish()
    }
}

/// One row of a login mailbox's arrival record
/// (`GET /api/v1/login-mailboxes/{account}/arrivals?since=<RFC 3339>`):
/// metadata only — no subject, body, address, link or code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LoginMailboxArrival {
    /// When the message arrived.
    pub arrived_at: DateTime<Utc>,
    /// The DKIM-authenticated sender domain, or the `From:` domain when it
    /// did not authenticate.
    pub sender_domain: String,
    /// Whether it authenticated.
    pub authenticated: bool,
    /// The dispatch outcome (`delivered`, or the drop reason).
    pub outcome: String,
}

/// The positive probe of an activation's verification record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PositiveProbeRecord {
    /// The probe login's nonce (the server checks it saw it taken).
    pub nonce: Uuid,
    /// `passed`.
    pub outcome: String,
    /// When the probe login was opened.
    pub opened_at: DateTime<Utc>,
    /// When it was taken.
    pub completed_at: DateTime<Utc>,
}

/// The negative probe of an activation's verification record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NegativeProbeRecord {
    /// The check mail's nonce (in its subject).
    pub check_nonce: String,
    /// `operator` or `outbound-channel`.
    pub sent_by: String,
    /// When it was sent: the start of the watched window.
    pub sent_at: DateTime<Utc>,
    /// When the operator confirmed it arrived in the account's inbox.
    pub confirmed_at: DateTime<Utc>,
    /// When the watched window ended.
    pub window_ended_at: DateTime<Utc>,
    /// `passed`.
    pub outcome: String,
}

/// `POST /api/v1/login-mailboxes/{account}/activate`: the verification
/// record of the Tier-2 gate (`specs/Email-Login-Link-Forwarding.md` § 5,
/// "Activation"). No address or secret. The server checks it against what
/// it saw itself — the probe it saw taken and the arrival record of the
/// negative window — before it sets the mailbox `active`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActivateLoginMailboxRequest {
    /// What ran the gate: `agent-interactive` (Tier 2) or `verify`
    /// (`ah credentials email-forwarding verify`, which confirms the
    /// operator's own rule without a read-back;
    /// `specs/Email-Login-Link-Forwarding.md` § 6).
    pub mode: String,
    /// The login sender profiles the rule forwards.
    pub sender_profiles: Vec<String>,
    /// The setup-scoped forwarding-confirmation sender domain, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_sender_domain: Option<String>,
    /// SHA-256 (hex) of the rule text the harness read, the address
    /// redacted.
    pub rule_digest: String,
    /// Whether the operator confirmed the harness-read summary.
    pub operator_confirmed: bool,
    /// The positive probe.
    pub positive_probe: PositiveProbeRecord,
    /// The negative probe.
    pub negative_probe: NegativeProbeRecord,
    /// When the agent run started.
    pub started_at: DateTime<Utc>,
    /// When the gate completed.
    pub completed_at: DateTime<Utc>,
}

/// Problem types of the login-mailbox routes: each is the last path segment
/// of the problem document's `type`
/// (`https://docs.example.com/errors/<code>`).
pub mod login_mailbox_problem {
    /// `404`: the server configures no inbound mailboxes.
    pub const NOT_CONFIGURED: &str = "inbound-mailboxes-not-configured";
    /// `404`: the caller owns no mailbox for the account.
    pub const NOT_FOUND: &str = "login-mailbox-not-found";
    /// `409`: the account already has a mailbox.
    pub const EXISTS: &str = "login-mailbox-exists";
    /// `409`: the caller is at the per-user cap.
    pub const LIMIT: &str = "login-mailbox-limit";
    /// `400`: the profile is unknown to this deployment.
    pub const UNKNOWN_PROFILE: &str = "unknown-sender-profile";
    /// `400`: the slug would push the local part past 64 octets.
    pub const SLUG_TOO_LONG: &str = "slug-too-long";
    /// `400`: the slug breaks the user slug rules.
    pub const INVALID_SLUG: &str = "invalid-slug";
    /// `400`: the account name breaks the registry rules.
    pub const INVALID_ACCOUNT: &str = "invalid-account";
    /// `400`: `ttlSeconds` is out of range.
    pub const INVALID_TTL: &str = "invalid-ttl";
    /// `400`: the body is not the route's request document.
    pub const INVALID_REQUEST: &str = "invalid-request";
    /// `410`: the pending login is consumed, closed, superseded or expired.
    pub const PENDING_LOGIN_GONE: &str = "pending-login-gone";
    /// `503`: the login mailbox store failed.
    pub const UNAVAILABLE: &str = "login-mailbox-unavailable";
    /// `503`: held mail was sealed under another replica's key.
    pub const KEY_MISMATCH: &str = "login-mail-key-mismatch";
    /// `401`: the request carries no authenticated user.
    pub const UNAUTHENTICATED: &str = "unauthenticated";
    /// `403`: the credential is not a user session.
    pub const FORBIDDEN_CREDENTIAL: &str = "user-session-required";
    /// `409`: the mailbox is `pending-verification`; only probes and
    /// forwarding confirmations are opened until the gate activates it.
    pub const CHANNEL_NOT_ACTIVE: &str = "channel-not-active";
    /// `409`: activation of a mailbox that is not `pending-verification`.
    pub const ALREADY_ACTIVE: &str = "login-mailbox-active";
    /// `400`: the verification record does not show every gate part passed.
    pub const VERIFICATION_INCOMPLETE: &str = "verification-incomplete";
    /// `409`: the server's own records contradict the verification record (no
    /// probe taken with that nonce, or a foreign arrival in the window).
    pub const VERIFICATION_FAILED: &str = "verification-failed";
    /// `400`: the custom forwarding-confirmation sender domain overlaps a
    /// login sender domain or the mail domain.
    pub const CONFIRMATION_DOMAIN_REFUSED: &str = "confirmation-domain-refused";
    /// The prefix of every problem type of these routes.
    pub const TYPE_PREFIX: &str = "https://docs.example.com/errors/";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_the_address_and_the_link() {
        let address = LoginMailboxAddressResponse {
            account: "acct".into(),
            slug: Some("acct".into()),
            address: "acct.login-secret@mail.example.test".into(),
            registered_at: Utc::now(),
        };
        assert!(!format!("{address:?}").contains("secret"));
        let taken = TakePendingLoginResponse {
            nonce: Uuid::nil(),
            sender_domain: "mail.example.test".into(),
            link: Some("https://example.test/magic#secret".into()),
            code: Some("123456".into()),
            consumed_at: Utc::now(),
        };
        let debug = format!("{taken:?}");
        assert!(
            !debug.contains("secret") && !debug.contains("123456"),
            "{debug}"
        );
    }

    #[test]
    fn requests_refuse_unknown_fields() {
        assert!(
            serde_json::from_value::<OpenPendingLoginRequest>(serde_json::json!({
                "profile": "claude",
                "senderDomains": ["attacker.example"],
            }))
            .is_err(),
            "raw sender domains are not part of the request"
        );
        let parsed: OpenPendingLoginRequest =
            serde_json::from_value(serde_json::json!({ "profile": "claude", "ttlSeconds": 120 }))
                .expect("parse");
        assert_eq!(parsed.ttl_seconds, Some(120));
    }
}
