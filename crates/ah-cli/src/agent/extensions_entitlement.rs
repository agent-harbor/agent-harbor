// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX9 — the PRODUCTION [`EntitlementSource`] for paid Extensions: a thin HTTP
//! client for the platform entitlement endpoint
//! `GET /api/v1/orgs/:org/entitlements/:sku`.
//!
//! This is the real, injectable production implementation the launch path
//! selects (tests inject `ah_extensions::InMemoryEntitlementSource` instead). It is
//! **wired to the PM1 platform endpoint**: the SKU price-catalog + per-SKU
//! entitlement backend is built in the separate `platform/` repo (tracked as
//! PM1). Until PM1's endpoint is live, this client's live call simply does not
//! reach a real backend — so a deployment with no configured/served platform
//! entitlement backend resolves paid Extensions to a fail-closed
//! [`EntitlementDecision::Unknown`], REFUSING them (free / skills-only Extensions are
//! unaffected). The response-parsing / decision mapping
//! ([`parse_entitlement_response`]) is deterministic and unit-tested; the
//! fail-closed gate itself lives in `ah_extensions::entitlement::enforce_entitlement`
//! and is exercised end-to-end by the launch-gate test in [`super::extensions_launch`].
//!
//! ## Documented endpoint contract (PM1)
//!
//! `GET {base}/api/v1/orgs/{org}/entitlements/{sku}` → JSON body:
//! ```json
//! { "sku": "extra-figma-pro", "entitled": true, "reason": null }
//! ```
//! - `200` + `entitled: true`  ⇒ [`EntitlementDecision::Entitled`].
//! - `200` + `entitled: false` ⇒ [`EntitlementDecision::NotEntitled`] (with `reason`).
//! - `403` / `404`             ⇒ [`EntitlementDecision::NotEntitled`] (no catalog entry / no access).
//! - any other status, a transport error, or an unparseable body
//!   ⇒ [`EntitlementDecision::Unknown`] (fail-closed).

use std::time::Duration;

use ah_extensions::entitlement::{EntitlementDecision, EntitlementSource};
use anyhow::Result;

/// Env var naming the platform ORG the launch checks entitlement against. Absent
/// ⇒ no org ⇒ paid Extensions fail-closed at the gate (the source is not consulted).
pub const PLATFORM_ORG_ENV: &str = "AH_PLATFORM_ORG";

/// Env var carrying an optional bearer token for the platform entitlement call.
pub const PLATFORM_TOKEN_ENV: &str = "AH_PLATFORM_TOKEN";

/// The production entitlement source: a thin HTTP client for the platform
/// entitlement endpoint. `base_url` is the platform service base
/// (`[network] service-base-url`); `None` means no platform is configured, so
/// every query resolves to fail-closed [`EntitlementDecision::Unknown`].
pub struct PlatformEntitlementSource {
    base_url: Option<String>,
    auth_token: Option<String>,
    timeout: Duration,
}

impl PlatformEntitlementSource {
    /// Build the source from a resolved platform base URL (`[network]
    /// service-base-url`) and an optional bearer token (`AH_PLATFORM_TOKEN`).
    pub fn new(base_url: Option<String>, auth_token: Option<String>) -> Self {
        Self {
            base_url: base_url.filter(|u| !u.trim().is_empty()),
            auth_token: auth_token.filter(|t| !t.trim().is_empty()),
            timeout: Duration::from_secs(5),
        }
    }

    /// The entitlement URL for `(org, sku)` against the configured base, or
    /// `None` when no base URL is configured.
    fn url_for(&self, org: &str, sku: &str) -> Option<String> {
        let base = self.base_url.as_ref()?.trim_end_matches('/');
        Some(format!(
            "{base}/api/v1/orgs/{}/entitlements/{}",
            urlencode(org),
            urlencode(sku)
        ))
    }
}

impl EntitlementSource for PlatformEntitlementSource {
    fn is_entitled(&self, org: &str, sku: &str) -> Result<EntitlementDecision> {
        let Some(url) = self.url_for(org, sku) else {
            return Ok(EntitlementDecision::Unknown {
                reason:
                    "no platform service-base-url configured; paid-Extension entitlement backend \
                         (PM1) unreachable"
                        .to_string(),
            });
        };

        // A platform whose catalog entry names a `ca_cert_file` (an internal-CA
        // hub) is trusted through the shared rustls configuration; any other
        // address keeps ureq's default agent.
        let agent = match ah_rest_client::trust::rustls_client_config(&url) {
            Some(tls) => ureq::AgentBuilder::new().tls_config(tls).build(),
            None => ureq::agent(),
        };
        let mut request = agent.get(&url).timeout(self.timeout);
        if let Some(token) = &self.auth_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }

        match request.call() {
            Ok(response) => {
                let status = response.status();
                let body = response.into_string().unwrap_or_default();
                Ok(parse_entitlement_response(status, &body))
            }
            // ureq surfaces a non-2xx as `Error::Status(code, response)`.
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().unwrap_or_default();
                Ok(parse_entitlement_response(status, &body))
            }
            Err(transport) => Ok(EntitlementDecision::Unknown {
                reason: format!("platform entitlement request failed: {transport}"),
            }),
        }
    }
}

/// Map a platform entitlement HTTP `(status, body)` to a decision (fail-closed).
/// Factored out so the mapping is deterministically unit-testable without a
/// live server.
pub fn parse_entitlement_response(status: u16, body: &str) -> EntitlementDecision {
    match status {
        200 => match serde_json::from_str::<serde_json::Value>(body) {
            Ok(value) => {
                let entitled = value.get("entitled").and_then(|v| v.as_bool());
                let reason = value.get("reason").and_then(|v| v.as_str()).map(|s| s.to_string());
                match entitled {
                    Some(true) => EntitlementDecision::Entitled,
                    Some(false) => EntitlementDecision::NotEntitled {
                        reason: reason.unwrap_or_else(|| "platform reports no entitlement".into()),
                    },
                    None => EntitlementDecision::Unknown {
                        reason: "platform entitlement response missing `entitled` field".into(),
                    },
                }
            }
            Err(error) => EntitlementDecision::Unknown {
                reason: format!("unparseable platform entitlement response: {error}"),
            },
        },
        // A missing catalog entry or a forbidden org is a positive "not entitled".
        403 | 404 => EntitlementDecision::NotEntitled {
            reason: format!("platform returned HTTP {status} for the entitlement query"),
        },
        other => EntitlementDecision::Unknown {
            reason: format!("unexpected platform entitlement HTTP status {other}"),
        },
    }
}

/// Minimal percent-encoding for a path segment (org / sku identifiers are
/// catalog slugs, but encode conservatively so a stray character can't break the
/// path or inject a segment).
fn urlencode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Resolve the requesting platform org for the launch entitlement check from the
/// environment (`AH_PLATFORM_ORG`). `None` ⇒ paid Extensions fail-closed.
pub fn platform_org_from_env() -> Option<String> {
    std::env::var(PLATFORM_ORG_ENV).ok().filter(|v| !v.trim().is_empty())
}

/// Resolve the optional platform bearer token (`AH_PLATFORM_TOKEN`).
///
/// A server's launch has no such variable: the token, when a paid Extension needs it,
/// comes on the launch's descriptor ([`ah_proc_contain::launch_secrets`]).
pub fn platform_token_from_env() -> Option<String> {
    ah_proc_contain::launch_secrets::held()
        .and_then(|held| held.platform_token.clone())
        .or_else(|| ah_proc_contain::server_secrets::var(PLATFORM_TOKEN_ENV).ok())
        .filter(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn parse_response_maps_status_and_body_fail_closed() {
        assert_eq!(
            parse_entitlement_response(200, r#"{"sku":"x","entitled":true,"reason":null}"#),
            EntitlementDecision::Entitled
        );
        assert!(matches!(
            parse_entitlement_response(200, r#"{"entitled":false,"reason":"expired"}"#),
            EntitlementDecision::NotEntitled { reason } if reason == "expired"
        ));
        assert!(matches!(
            parse_entitlement_response(404, ""),
            EntitlementDecision::NotEntitled { .. }
        ));
        assert!(matches!(
            parse_entitlement_response(403, ""),
            EntitlementDecision::NotEntitled { .. }
        ));
        // Unparseable body / missing field / unexpected status ⇒ Unknown (fail-closed).
        assert!(matches!(
            parse_entitlement_response(200, "not json"),
            EntitlementDecision::Unknown { .. }
        ));
        assert!(matches!(
            parse_entitlement_response(200, r#"{"sku":"x"}"#),
            EntitlementDecision::Unknown { .. }
        ));
        assert!(matches!(
            parse_entitlement_response(500, ""),
            EntitlementDecision::Unknown { .. }
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unconfigured_source_is_unknown_fail_closed() {
        let source = PlatformEntitlementSource::new(None, None);
        assert!(matches!(
            source.is_entitled("acme", "extra-figma-pro").unwrap(),
            EntitlementDecision::Unknown { .. }
        ));
    }
}
