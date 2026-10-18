// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contracts of the remote LLM proxy's server side
//! (`specs/Remote-LLM-Proxy.md` § Device authentication and § Certificate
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
}
