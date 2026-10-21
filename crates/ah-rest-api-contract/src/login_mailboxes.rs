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
