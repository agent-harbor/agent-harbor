// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contracts of the remote LLM proxy's server side
//! (`specs/Remote-LLM-Proxy-Trust.md` § Device authentication and § Certificate
//! distribution; `specs/REST-Service/API.md` § "Remote LLM Proxy"; milestone
//! M3 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! Every route lives under `/api/v1/llm-proxy`:
//!
//! - `POST /device-tokens` ([`IssueDeviceTokenRequest`] →
//!   [`IssuedLlmProxyToken`]): a user session issues a device proxy token
//!   (`ahpx_…`) for one device. The value is in this response only.
//! - `GET /tokens` ([`LlmProxyTokenList`]) and `DELETE /tokens/{token_id}`
//!   ([`LlmProxyTokenSummary`]): list and revoke tokens; never a value.
//! - `POST /devices/{device_id}/revoke` and `.../allow`
//!   ([`LlmProxyDeviceState`]): device revocation (decision Q13).
//! - `POST /service-tokens` ([`IssueServiceTokenRequest`] →
//!   [`IssuedLlmProxyToken`]): an organization owner or operator mints the
//!   proxy's service token (`ahps_…`, decision Q3).
//! - `POST /tokens/introspect` ([`LlmProxyIntrospectionRequest`] →
//!   [`LlmProxyIntrospectionResponse`]): the proxy, authenticated with its
//!   service token, asks whether a device token is active (decision Q1,
//!   after RFC 7662 OAuth 2.0 Token Introspection,
//!   <https://www.rfc-editor.org/rfc/rfc7662>).
//! - `PUT /registration` ([`LlmProxyRegistrationRequest`]) with the service
//!   token, `GET /registration` ([`LlmProxyRegistration`]) with a user
//!   session: the authenticated fingerprint report (decision Q4).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Prefix of a device proxy token.
pub const LLM_PROXY_DEVICE_TOKEN_PREFIX: &str = "ahpx_";
/// Prefix of a proxy service token.
pub const LLM_PROXY_SERVICE_TOKEN_PREFIX: &str = "ahps_";

/// The kind of a proxy token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LlmProxyTokenKind {
    /// Issued to one device; presented to the proxy.
    Device,
    /// Authenticates a proxy to the server.
    Service,
}

/// `POST /api/v1/llm-proxy/device-tokens`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct IssueDeviceTokenRequest {
    /// The device the token is for: its 32 lowercase hexadecimal
    /// `ah_device_id::DeviceId`.
    pub device_id: String,
    /// Optional operator-facing name (at most 128 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Lifetime in seconds: 3600 (1 hour) to 31536000 (365 days);
    /// 7776000 (90 days) when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_seconds: Option<u64>,
}

/// `POST /api/v1/llm-proxy/service-tokens`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct IssueServiceTokenRequest {
    /// Name of the proxy the token is for (1-128 characters).
    pub name: String,
    /// Optional lifetime in seconds (at least 3600); no expiry when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_seconds: Option<u64>,
    /// What the proxy may do beyond introspection and registration:
    /// `account-limits:write` (post limit observations to
    /// `POST /api/v1/account-limits/observations:batch`,
    /// `specs/Account-Limits-Dashboard.md` § REST API), `account-limits:read`
    /// (read `GET /api/v1/account-limits/{account_id}/history` only,
    /// `specs/Loss-Metrics.md` § Design) and `llm-usage:write` (post usage
    /// records, `specs/LLM-Request-Capture.md` LRC-AREQ1). None when omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// A newly issued token. `token` appears in this response only; the server
/// keeps its SHA-256.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct IssuedLlmProxyToken {
    /// The token's non-secret id (for listing and revocation).
    pub token_id: String,
    /// The token value (`ahpx_…` or `ahps_…`).
    pub token: String,
    /// Its kind.
    pub kind: LlmProxyTokenKind,
    /// The device (device tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// The label or proxy name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Issue time.
    pub created_at: DateTime<Utc>,
    /// Expiry (always set for device tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for IssuedLlmProxyToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedLlmProxyToken")
            .field("token_id", &self.token_id)
            .field("token", &"<redacted>")
            .field("kind", &self.kind)
            .field("device_id", &self.device_id)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// A stored token, as listed. Never carries the value or its digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyTokenSummary {
    /// The token id.
    pub token_id: String,
    /// Its kind.
    pub kind: LlmProxyTokenKind,
    /// The device (device tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// The label or proxy name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The issuing user, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Issue time.
    pub created_at: DateTime<Utc>,
    /// Expiry, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// Revocation time, if revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
    /// Whether the token's device is revoked.
    pub device_revoked: bool,
    /// Whether the token is usable now: not revoked, not expired, device not
    /// revoked.
    pub active: bool,
    /// A service token's scopes (`account-limits:write`,
    /// `account-limits:read`, `llm-usage:write`); empty for device tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// `GET /api/v1/llm-proxy/tokens`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyTokenList {
    /// Newest first.
    pub tokens: Vec<LlmProxyTokenSummary>,
}

/// `POST /api/v1/llm-proxy/devices/{device_id}/revoke` (optional body).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct RevokeLlmProxyDeviceRequest {
    /// Why (at most 256 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A device's proxy access after a revoke or allow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyDeviceState {
    /// The device.
    pub device_id: String,
    /// Whether the device is revoked (cannot be issued tokens).
    pub revoked: bool,
    /// When it was revoked, if revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
    /// Tokens revoked by this call (revoke only).
    pub tokens_revoked: u64,
}

/// `POST /api/v1/llm-proxy/tokens/introspect`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyIntrospectionRequest {
    /// The device token a client presented to the proxy.
    pub token: String,
}

impl std::fmt::Debug for LlmProxyIntrospectionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LlmProxyIntrospectionRequest { token: <redacted> }")
    }
}

/// Why an introspected token is inactive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LlmProxyInactiveReason {
    /// No device token of the service token's organization has this value.
    Unknown,
    /// The token, or its device, is revoked.
    Revoked,
    /// The token expired.
    Expired,
}

/// The introspection answer. An inactive token carries only `active` and
/// `reason`; it is an answer, not an error, so a client never mistakes it
/// for a transient failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyIntrospectionResponse {
    /// Whether the token is usable now.
    pub active: bool,
    /// Why not (inactive only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<LlmProxyInactiveReason>,
    /// The token id (active only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    /// The device the token belongs to (active only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// The user who issued it, when known (active only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// The organization (active only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// Expiry (active only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

impl LlmProxyIntrospectionResponse {
    /// An inactive answer.
    pub fn inactive(reason: LlmProxyInactiveReason) -> Self {
        Self {
            active: false,
            reason: Some(reason),
            token_id: None,
            device_id: None,
            user_id: None,
            org_id: None,
            expires_at: None,
        }
    }
}

/// The name constraints of the proxy's CA (RFC 5280 §4.2.1.10), as the proxy
/// reads them back from its certificate. iPAddress subtrees are CIDR strings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyNameConstraints {
    /// Permitted DNS subtrees.
    #[serde(default)]
    pub permitted_dns: Vec<String>,
    /// Permitted iPAddress subtrees.
    #[serde(default)]
    pub permitted_ip: Vec<String>,
    /// Excluded DNS subtrees.
    #[serde(default)]
    pub excluded_dns: Vec<String>,
    /// Excluded iPAddress subtrees.
    #[serde(default)]
    pub excluded_ip: Vec<String>,
}

/// `PUT /api/v1/llm-proxy/registration`: the proxy's CA certificate
/// fingerprint and metadata (never the key).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyRegistrationRequest {
    /// The `https://` URL devices reach the proxy at.
    pub url: String,
    /// Lowercase hex SHA-256 of the CA certificate's DER encoding.
    pub sha256: String,
    /// The CA's `notAfter`.
    pub not_after: DateTime<Utc>,
    /// When the CA was generated (strictly increases across rotations).
    pub rotated_at: DateTime<Utc>,
    /// The CA's name constraints.
    pub name_constraints: LlmProxyNameConstraints,
    /// The vault device id of the credential store the proxy serves
    /// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host);
    /// devices of the same vault hand their rotating logins over to it.
    /// Absent when the store does not belong to an enrolled vault device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_device: Option<String>,
    /// Lowercase hex SHA-256 of that vault's identity Ed25519 public key.
    /// A device compares `held_accounts` with its own accounts, and hands
    /// logins over, only when this is its own vault's fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_fingerprint: Option<String>,
    /// The rotating logins the proxy host holds (§ Sync of held logins):
    /// names and states only, never a token or a token hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_accounts: Vec<LlmProxyHeldAccount>,
    /// The health of the custodian's unattended sync and of the limit view
    /// it leaves for the proxy (`specs/Vault-Account-Registry.md` decision
    /// Q75, `specs/Vault-Account-Credentials-Operations.md` decision Q86).
    /// Absent when the store is not a vault device's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custodian: Option<LlmProxyCustodianHealth>,
}

/// What the proxy host reports about the custodian's unattended sync and the
/// limit view it reads (decisions Q75 and Q86). States and times only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyCustodianHealth {
    /// `fresh`, `stale` (`limit_view_stale`: older than 15 minutes; its load
    /// is ignored) or `missing` (`limit_view_missing`).
    pub limit_view: String,
    /// When the view the proxy reads was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_view_written_at: Option<DateTime<Utc>>,
    /// What the last sync did with the view, when it says
    /// (`no_sync_server`, `sync_server_unreachable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_view_note: Option<String>,
    /// `ok`, `stale` (no success within 15 minutes), `failing` (the last run
    /// failed) or `never` (no run recorded).
    pub custodian_sync: String,
    /// When the custodian's sync last succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custodian_sync_succeeded_at: Option<DateTime<Utc>>,
}

/// One rotating login a proxy host holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyHeldAccount {
    /// The agent (`codex`, `grok`).
    pub agent: String,
    /// The account name in the proxy host's registry.
    pub account: String,
    /// The vault device that holds it.
    pub holder_device: String,
    /// When custody started.
    pub since: DateTime<Utc>,
    /// The state of its refreshes.
    pub state: LlmProxyHeldState,
    /// When the proxy first reported this state.
    pub state_changed_at: DateTime<Utc>,
}

/// The refresh state of a held login
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum LlmProxyHeldState {
    /// Served; the last refresh (if any) succeeded.
    Ok,
    /// A refresh is in flight.
    Refreshing,
    /// The last refresh failed transiently; retried on the next request.
    RefreshUnavailable,
    /// The refresh was rejected; the operator must log in again.
    NeedsLogin,
    /// The provider reported refresh-token reuse.
    ReuseDetected,
}

impl LlmProxyHeldState {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refreshing => "refreshing",
            Self::RefreshUnavailable => "refresh_unavailable",
            Self::NeedsLogin => "needs_login",
            Self::ReuseDetected => "reuse_detected",
        }
    }
}

/// The fingerprint report devices verify the proxy's CA against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyRegistration {
    /// The `https://` URL devices reach the proxy at.
    pub url: String,
    /// Lowercase hex SHA-256 of the CA certificate's DER encoding.
    pub sha256: String,
    /// The CA's `notAfter`.
    pub not_after: DateTime<Utc>,
    /// When the CA was generated.
    pub rotated_at: DateTime<Utc>,
    /// The CA's name constraints.
    pub name_constraints: LlmProxyNameConstraints,
    /// When the proxy pushed this report.
    pub updated_at: DateTime<Utc>,
    /// The vault device id of the credential store the proxy serves
    /// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host);
    /// devices of the same vault hand their rotating logins over to it.
    /// Absent when the store does not belong to an enrolled vault device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_device: Option<String>,
    /// Lowercase hex SHA-256 of that vault's identity Ed25519 public key.
    /// A device compares `held_accounts` with its own accounts, and hands
    /// logins over, only when this is its own vault's fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_fingerprint: Option<String>,
    /// The rotating logins the proxy host holds (§ Sync of held logins):
    /// names and states only, never a token or a token hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_accounts: Vec<LlmProxyHeldAccount>,
    /// The health of the custodian's unattended sync and of the limit view
    /// it leaves for the proxy (`specs/Vault-Account-Registry.md` decision
    /// Q75, `specs/Vault-Account-Credentials-Operations.md` decision Q86).
    /// Absent when the store is not a vault device's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custodian: Option<LlmProxyCustodianHealth>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_token_and_introspection_request_debug_are_redacted() {
        let issued = IssuedLlmProxyToken {
            token_id: "id".into(),
            token: "ahpx_secretvalue".into(),
            kind: LlmProxyTokenKind::Device,
            device_id: None,
            label: None,
            created_at: Utc::now(),
            expires_at: None,
        };
        assert!(!format!("{issued:?}").contains("secretvalue"));
        let request = LlmProxyIntrospectionRequest {
            token: "ahpx_secretvalue".into(),
        };
        assert!(!format!("{request:?}").contains("secretvalue"));
    }

    #[test]
    fn inactive_introspection_carries_only_the_reason() {
        let value = serde_json::to_value(LlmProxyIntrospectionResponse::inactive(
            LlmProxyInactiveReason::Revoked,
        ))
        .expect("serialize");
        assert_eq!(
            value,
            serde_json::json!({"active": false, "reason": "revoked"})
        );
    }

    #[test]
    fn registration_request_refuses_unknown_fields() {
        let body = serde_json::json!({
            "url": "https://proxy.example.com:18443",
            "sha256": "0".repeat(64),
            "not_after": "2036-01-01T00:00:00Z",
            "rotated_at": "2026-01-01T00:00:00Z",
            "name_constraints": {"permitted_dns": ["api.anthropic.com"]},
            "ca_key": "never"
        });
        assert!(serde_json::from_value::<LlmProxyRegistrationRequest>(body).is_err());
    }

    #[test]
    fn registration_custody_fields_are_optional_and_round_trip() {
        let base = serde_json::json!({
            "url": "https://proxy.example.com:18443",
            "sha256": "0".repeat(64),
            "not_after": "2036-01-01T00:00:00Z",
            "rotated_at": "2026-01-01T00:00:00Z",
            "name_constraints": {
                "permitted_dns": ["chatgpt.com"],
                "permitted_ip": [],
                "excluded_dns": [],
                "excluded_ip": []
            }
        });
        let plain: LlmProxyRegistrationRequest =
            serde_json::from_value(base.clone()).expect("an old proxy's body parses");
        assert!(plain.vault_device.is_none() && plain.held_accounts.is_empty());
        let value = serde_json::to_value(&plain).expect("serialize");
        assert!(value.get("vault_device").is_none() && value.get("held_accounts").is_none());

        let mut with_custody = base;
        with_custody["vault_device"] = "0a1b".into();
        with_custody["vault_fingerprint"] = "f".repeat(64).into();
        with_custody["held_accounts"] = serde_json::json!([{
            "agent": "codex", "account": "work", "holder_device": "0a1b",
            "since": "2026-10-22T09:00:00Z", "state": "needs_login",
            "state_changed_at": "2026-10-22T10:00:00Z"
        }]);
        let parsed: LlmProxyRegistrationRequest =
            serde_json::from_value(with_custody.clone()).expect("custody parses");
        assert_eq!(parsed.held_accounts[0].state, LlmProxyHeldState::NeedsLogin);
        assert_eq!(
            serde_json::to_value(&parsed).expect("serialize"),
            with_custody
        );
        with_custody["held_accounts"][0]["refresh_token_sha256"] = "x".into();
        assert!(
            serde_json::from_value::<LlmProxyRegistrationRequest>(with_custody).is_err(),
            "a held account carries no other field"
        );
    }
}

/// `POST /api/v1/llm-proxy/usage`: the remote proxy's usage records
/// (`specs/LLM-Request-Capture.md` LRC-AREQ1, "remote proxy";
/// `specs/REST-Service/API.md` § "Remote LLM Proxy"). Authenticated with the
/// proxy's service token, which needs the `llm-usage:write` scope
/// (`ah_local_db::LLM_USAGE_WRITE_SCOPE`).
pub const LLM_PROXY_USAGE_PATH: &str = "/api/v1/llm-proxy/usage";

/// The most records one [`LlmProxyUsageBatch`] may carry.
pub const LLM_PROXY_USAGE_BATCH_MAX: usize = 500;

/// One item of a [`LlmProxyUsageBatch`]: a usage record of one request the
/// proxy served under a capture session, or (no `record`) the notice that
/// the capture session was opened, so the hub can serve the session's event
/// stream before its first request completes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyUsageItem {
    /// The capture session the request was served under.
    pub capture_session_id: String,
    /// The Agent Harbor session the capture session was opened for: the
    /// session whose event stream the hub forwards the record on.
    pub ah_session_id: String,
    /// The device the capture session is bound to.
    pub device_id: String,
    /// Lowercase hex SHA-256 of the device proxy token the capture session is
    /// bound to: the identity the proxy authenticated, through which the hub
    /// binds the session's records to the user who issued that token (the
    /// device itself cannot name another identity). The hub already stores
    /// the same digest; no token value crosses here.
    pub token_sha256: String,
    /// The usage record; `None` for the opening notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<crate::types::SessionLlmUsageEvent>,
    /// The record's number within its capture session, from 1, stamped when
    /// the proxy produced it and kept across a re-post
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Record numbers"). `None`
    /// for the opening notice, and from a proxy that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

/// The body of [`LLM_PROXY_USAGE_PATH`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyUsageBatch {
    /// At most [`LLM_PROXY_USAGE_BATCH_MAX`] items, in the order the proxy
    /// produced them.
    pub items: Vec<LlmProxyUsageItem>,
}

/// The answer to [`LLM_PROXY_USAGE_PATH`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyUsageAccepted {
    /// How many items the hub took.
    pub accepted: usize,
    /// How many it did not attach: items of a session already bound to
    /// another owner, or that the hub's bounds have no room for.
    #[serde(default)]
    pub refused: usize,
}

/// The most bytes of a usage record's `model`, `account`, `providerHost`,
/// `requestId`, `role` and `source` the hub accepts
/// ([`LLM_PROXY_USAGE_PATH`]); a longer one refuses the batch (`400`).
pub const LLM_USAGE_TEXT_MAX: usize = 256;
/// The most usage-window headers one record may carry.
pub const LLM_USAGE_WINDOW_HEADERS_MAX: usize = 64;
/// The most bytes of one record's `windowHeaders` JSON.
pub const LLM_USAGE_WINDOW_HEADERS_BYTES_MAX: usize = 8 * 1024;
/// The most bytes of one record's provider usage object
/// (`usage.raw_provider_usage_json`).
pub const LLM_USAGE_RAW_USAGE_BYTES_MAX: usize = 16 * 1024;
/// The most bytes of one record in its JSON form.
pub const LLM_USAGE_RECORD_BYTES_MAX: usize = 32 * 1024;

// ---------------------------------------------------------------------------
// Context-breakdown asks (LRC-AREQ4)
// ---------------------------------------------------------------------------

/// `GET /api/v1/llm-proxy/context-requests[?wait=<seconds, 0..30>]`: how the
/// hub reaches the proxy that holds a session's request bodies for `GET
/// /api/v1/sessions/{id}/context-breakdown`
/// (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Carrier and authorization";
/// `specs/REST-Service/API.md` § "Remote LLM Proxy"). The proxy keeps no
/// inbound channel from the hub: it long-polls here, with its service token
/// (scope `llm-usage:write`), and answers each ask on
/// [`llm_proxy_context_answer_path`].
pub const LLM_PROXY_CONTEXT_REQUESTS_PATH: &str = "/api/v1/llm-proxy/context-requests";

/// The longest a poll of [`LLM_PROXY_CONTEXT_REQUESTS_PATH`] may wait, seconds.
pub const LLM_PROXY_CONTEXT_WAIT_MAX_SECS: u64 = 30;

/// The most asks one poll of [`LLM_PROXY_CONTEXT_REQUESTS_PATH`] returns.
pub const LLM_PROXY_CONTEXT_REQUESTS_MAX: usize = 8;

/// The path a proxy answers ask `id` on (`POST`, the same token).
pub fn llm_proxy_context_answer_path(id: &str) -> String {
    format!("{LLM_PROXY_CONTEXT_REQUESTS_PATH}/{id}")
}

/// One ask the hub hands a polling proxy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyContextRequest {
    /// The ask's id, which the answer names.
    pub id: String,
    /// The Agent Harbor session asked about.
    pub ah_session_id: String,
    /// The capture session the proxy holds the bodies under (the one its
    /// usage items named for the session).
    pub capture_session_id: String,
    /// The request the caller wants (the viewer's latest `main` usage
    /// record); absent: the last `main` request that completed with usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Recompute instead of answering from the per-`(session, requestId)`
    /// cache.
    #[serde(default)]
    pub refresh: bool,
    /// When the ask expires (Unix ms, the hub's clock); the proxy does not
    /// answer after it.
    pub deadline_ms: u64,
}

/// The answer to [`LLM_PROXY_CONTEXT_REQUESTS_PATH`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxyContextRequests {
    /// At most [`LLM_PROXY_CONTEXT_REQUESTS_MAX`] asks; empty when the wait
    /// elapsed with none.
    pub requests: Vec<LlmProxyContextRequest>,
}

/// The error half of a proxy's answer to an ask.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyContextError {
    /// One of `request_superseded`, `body_unavailable`, `unparseable_body`,
    /// `holder_error` (the Context Breakdown table's codes, which the hub
    /// relays with that table's status); another value is a `holder_error`.
    pub code: String,
    /// Why the body is unavailable (`body_unavailable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The request the holder keeps (`request_superseded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_request_id: Option<String>,
}

/// The body of `POST /api/v1/llm-proxy/context-requests/{id}`: a result or an
/// error, at most 256 KiB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxyContextAnswer {
    /// The breakdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<crate::context_breakdown::ContextBreakdown>,
    /// The error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<LlmProxyContextError>,
}
