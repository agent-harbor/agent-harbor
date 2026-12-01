// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX9 — the PRODUCTION [`EntitlementSource`] for paid Extensions on the **REST
//! server** materialization path.
//!
//! When the REST task-creation seam consumes a structured `ExtensionsRequest` and
//! materializes it server-side ([`crate::extensions_consume::consume_task_extras`]),
//! a PAID Extension (one declaring a `[pricing]` `sku`) must clear the platform
//! entitlement gate before it is materialized — exactly as the local `ah-cli`
//! launch path does. This module is the server's real, injectable production
//! [`EntitlementSource`]: a thin HTTP client for the platform entitlement
//! endpoint `GET /api/v1/orgs/:org/entitlements/:sku`.
//!
//! It mirrors `ah-cli`'s `agent::extensions_entitlement::PlatformEntitlementSource`
//! (the local launch path's production source) but lives in the server crate so
//! the executor can inject it without a reverse dependency on the CLI binary
//! crate. The **decision mapping is shared** — both clients route the platform
//! response through [`ah_extensions::parse_entitlement_response`], so there is one
//! wire-shape contract, not two. Tests inject `ah_extensions::InMemoryEntitlementSource`
//! against the same [`EntitlementSource`] seam, so there is no test-only branch
//! in the production path.
//!
//! ## Fail-closed posture
//!
//! - A **free** Extension (no `[pricing]` sku) is never checked (see the resolver's
//!   EX9 clamp) and always passes.
//! - A **paid** Extension consults this source. When no platform base URL is
//!   configured (OSS / local deployments where `platform.billing-service-url` is
//!   unset), every query resolves to [`EntitlementDecision::Unknown`] and the
//!   gate REFUSES — so a paid Extension can never be materialized on a deployment
//!   with no entitlement backend. Only a positively `entitled: true` answer from
//!   a reachable platform lets a paid Extension through.

use std::time::Duration;

use ah_extensions::entitlement::{
    EntitlementDecision, EntitlementSource, parse_entitlement_response,
};
use anyhow::Result;

/// Env var carrying an optional bearer token for the platform entitlement call
/// the server makes on the task-materialization path.
pub const PLATFORM_TOKEN_ENV: &str = "AH_PLATFORM_TOKEN";

/// The server-side production entitlement source: a thin blocking HTTP client
/// for the platform entitlement endpoint.
///
/// `base_url` is the platform commercial-API base (the server's
/// `platform.billing-service-url`); `None` means no platform is configured, so
/// every query resolves to fail-closed [`EntitlementDecision::Unknown`].
///
/// A blocking (`ureq`) client is used deliberately: the resolver's
/// [`EntitlementSource::is_entitled`] is a synchronous trait method invoked from
/// inside the executor's async materialization task, and `ureq` (unlike
/// `reqwest::blocking`) carries no nested tokio runtime, so it is safe to call
/// there. Only a PAID Extension ever triggers a network call (free Extensions never
/// consult the source), so the blocking call is rare.
pub struct PlatformEntitlementSource {
    base_url: Option<String>,
    auth_token: Option<String>,
    timeout: Duration,
}

impl PlatformEntitlementSource {
    /// Build the source from a resolved platform base URL
    /// (`platform.billing-service-url`) and an optional bearer token
    /// (`AH_PLATFORM_TOKEN`). An empty/whitespace base URL is treated as absent.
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
                reason: "no platform billing-service-url configured; paid-Extension entitlement \
                         backend (PM1) unreachable"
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

/// Resolve the optional platform bearer token (`AH_PLATFORM_TOKEN`) for the
/// server's entitlement calls.
pub fn platform_token_from_env() -> Option<String> {
    ah_proc_contain::server_secrets::var(PLATFORM_TOKEN_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// The deployment's paid-Extension entitlement source: the platform endpoint at
/// `config`'s billing-service URL with the `AH_PLATFORM_TOKEN` bearer, which
/// answers every paid-Extension query fail-closed `Unknown` when no platform is
/// configured. The task executor and the hosted dispatch, which assembles a
/// placed session's prompt, resolve Extensions through the same source.
pub fn platform_entitlement_source(
    config: &crate::config::ServerConfig,
) -> std::sync::Arc<dyn EntitlementSource + Send + Sync> {
    std::sync::Arc::new(PlatformEntitlementSource::new(
        config.platform.billing_service_url.clone(),
        platform_token_from_env(),
    ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn no_base_url_is_unknown_fail_closed() {
        let source = PlatformEntitlementSource::new(None, None);
        assert!(matches!(
            source.is_entitled("acme", "extra-figma-pro").unwrap(),
            EntitlementDecision::Unknown { .. }
        ));
        // An empty/whitespace base URL is also treated as absent.
        let source = PlatformEntitlementSource::new(Some("   ".to_string()), None);
        assert!(matches!(
            source.is_entitled("acme", "extra-figma-pro").unwrap(),
            EntitlementDecision::Unknown { .. }
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn url_is_percent_encoded_per_segment() {
        let source = PlatformEntitlementSource::new(Some("https://p.example/".to_string()), None);
        assert_eq!(
            source.url_for("acme corp", "extra/figma").unwrap(),
            "https://p.example/api/v1/orgs/acme%20corp/entitlements/extra%2Ffigma"
        );
    }

    #[cfg(test)]
    mod ca_trust_tests {
        use super::*;

        /// The platform entitlement lookup reaches a platform behind an internal
        /// CA through its catalog `ca_cert_file` (M2 item 0). Real TLS, no mock;
        /// only the handshake is asserted. `ureq` blocks, so the call runs off the
        /// runtime that drives the test server.
        #[tokio::test(flavor = "multi_thread")]
        async fn platform_entitlement_lookup_trusts_the_catalog_ca() {
            ah_rest_client::trust::test_tls::assert_trusts_catalog_ca("{}", |url| async move {
                let _ = tokio::task::spawn_blocking(move || {
                    let source = PlatformEntitlementSource::new(Some(url), None);
                    let _ = ah_extensions::entitlement::EntitlementSource::is_entitled(
                        &source, "org", "sku",
                    );
                })
                .await;
            })
            .await;
        }
    }
}
