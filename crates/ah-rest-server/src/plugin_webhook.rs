// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The experimental plugin inbound webhook route: `POST /extras/{plugin}/webhook`.
//!
//! This is the `ah-rest-server` seam for the Plugin Framework `webhook` capability
//! (X2) and its live-delivery extension (F3). The heavy lifting — HMAC-SHA256
//! signature verification — lives in the fast, unit-tested
//! [`ah_plugin_protocol::webhook`] module; this file wires an axum handler that
//! gates on `experimental.plugins`, resolves the plugin's webhook secret(s) from
//! host config, verifies the signature, and — the F3 addition — FORWARDS the
//! verified payload to the running plugin host so the subscribed forge provider can
//! consume it live. Everything is inert unless the framework is enabled.
//!
//! ## Tenant routing (security-critical, F3)
//!
//! A webhook for plugin `P` must reach ONLY the correct tenant's provider
//! subscription — never fan to every tenant. The mapping is a **per-`(tenant,
//! plugin)` webhook secret**: each tenant that subscribes plugin `P` to a forge
//! configures its OWN secret in that forge's webhook settings. The server resolves
//! every `(tenant, secret)` candidate for `P` and verifies the inbound signature
//! against each; the tenant whose secret verifies is the delivery's SOLE target.
//!
//! This cannot leak: HMAC-SHA256 is a keyed MAC, so a payload signed with tenant
//! A's secret verifies against A's secret alone. A tenant with a different secret
//! never matches (verification fails); a tenant that never subscribed has no
//! candidate secret and is never even considered. So a verified webhook is
//! attributed to exactly one tenant, and an unverifiable one is rejected `401`
//! before any host or tenant sees it. See `resolve_plugin_webhook_secrets` +
//! `route_to_tenant`, and the tests below.
//!
//! See `specs/Plugin-Framework.md` §"Host Capabilities" and
//! `specs/Forge-CI-Provider-Contracts.md` §"Events".

use ah_plugin_protocol::webhook::{WEBHOOK_SIGNATURE_HEADER, verify_signature};
use axum::{
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use crate::plugin_frames::{DEFAULT_TENANT, WebhookDeliveryRecord, plugin_frame_hub};

/// The forge event-type headers we recognize, in precedence order. The first
/// present one names the event kind the provider normalizes (`pull_request`,
/// `pull_request_review`, …). GitHub uses `X-GitHub-Event`; GitLab
/// `X-Gitlab-Event`; a generic sender may use `X-AH-Plugin-Event`.
const EVENT_TYPE_HEADERS: &[&str] = &["x-github-event", "x-gitlab-event", "x-ah-plugin-event"];

/// Whether the Plugin Framework is enabled (`experimental.plugins`, or the
/// `AH_EXPERIMENTAL_PLUGINS=1` env override). Resolved exactly as the frame/extras
/// handlers resolve it, so the REST surface never diverges.
fn plugins_enabled_from_host_config() -> bool {
    crate::plugin_frames::plugin_frames_enabled()
}

/// Resolve every `(tenant, secret)` webhook-secret candidate for a plugin, from
/// host config and env. Empty ⇒ the plugin has no configured secret (→ the route
/// 404s, revealing nothing). Sources, later ones overriding a same-tenant earlier:
///
/// - config `experimental.plugins.webhookSecrets.<plugin>` (string) → the
///   single-tenant [`DEFAULT_TENANT`] secret (backwards compatible);
/// - config `experimental.plugins.tenantWebhookSecrets.<plugin>` (object
///   `{ tenant: secret }`) → a per-tenant secret each;
/// - env `AH_PLUGIN_WEBHOOK_SECRET_<PLUGIN>` (string) → the [`DEFAULT_TENANT`]
///   secret; and
/// - env `AH_PLUGIN_WEBHOOK_SECRETS_<PLUGIN>` (JSON `{ tenant: secret }`) →
///   per-tenant secrets.
fn resolve_plugin_webhook_secrets(plugin: &str) -> Vec<(String, Vec<u8>)> {
    use std::collections::BTreeMap;
    let mut secrets: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    let paths = config_core::paths::discover_paths(None);
    if let Ok(loaded) = config_core::load_all(&paths, None) {
        let plugins = loaded.json.get("experimental").and_then(|e| e.get("plugins"));
        if let Some(secret) = plugins
            .and_then(|p| p.get("webhookSecrets"))
            .and_then(|s| s.get(plugin))
            .and_then(|v| v.as_str())
        {
            secrets.insert(DEFAULT_TENANT.to_string(), secret.as_bytes().to_vec());
        }
        if let Some(map) = plugins
            .and_then(|p| p.get("tenantWebhookSecrets"))
            .and_then(|s| s.get(plugin))
            .and_then(|v| v.as_object())
        {
            for (tenant, v) in map {
                if let Some(secret) = v.as_str() {
                    secrets.insert(tenant.clone(), secret.as_bytes().to_vec());
                }
            }
        }
    }

    let up = plugin.to_uppercase().replace('-', "_");
    // Through `server_secrets::var`: a daemon took these out of its environment
    // at start-up.
    if let Ok(secret) =
        ah_proc_contain::server_secrets::var(format!("AH_PLUGIN_WEBHOOK_SECRET_{up}"))
    {
        secrets.insert(DEFAULT_TENANT.to_string(), secret.into_bytes());
    }
    if let Ok(json) =
        ah_proc_contain::server_secrets::var(format!("AH_PLUGIN_WEBHOOK_SECRETS_{up}"))
    {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&json)
        {
            for (tenant, v) in map {
                if let Some(secret) = v.as_str() {
                    secrets.insert(tenant, secret.as_bytes().to_vec());
                }
            }
        }
    }

    secrets.into_iter().collect()
}

/// The tenant a signed payload belongs to: the first candidate whose secret
/// HMAC-verifies the body. `None` when the signature is missing/invalid for every
/// candidate — i.e. the payload was not signed by any subscribed tenant's secret,
/// so it is rejected before any tenant sees it.
fn route_to_tenant(
    candidates: &[(String, Vec<u8>)],
    body: &[u8],
    signature: Option<&str>,
) -> Option<String> {
    let header = signature?;
    for (tenant, secret) in candidates {
        if verify_signature(secret, body, header).is_ok() {
            return Some(tenant.clone());
        }
    }
    None
}

/// Extract the forge event-type header (lower-cased match), if any.
fn extract_event_type(headers: &HeaderMap) -> String {
    for name in EVENT_TYPE_HEADERS {
        if let Some(v) = headers.get(*name).and_then(|v| v.to_str().ok()) {
            return v.to_string();
        }
    }
    String::new()
}

/// `POST /extras/{plugin}/webhook` — verify an inbound, signed webhook for a
/// plugin and, on success, FORWARD it to the running host for the resolved tenant.
/// Returns `202 Accepted` on a valid signature (payload forwarded), `401
/// Unauthorized` on a missing/invalid one (nothing forwarded), and `404 Not Found`
/// when the framework is disabled or the plugin has no configured secret (so a
/// probe cannot enumerate plugins).
pub async fn handle_plugin_webhook(
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !plugins_enabled_from_host_config() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let candidates = resolve_plugin_webhook_secrets(&plugin);
    if candidates.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let signature = headers.get(WEBHOOK_SIGNATURE_HEADER).and_then(|v| v.to_str().ok());
    let Some(tenant) = route_to_tenant(&candidates, &body, signature) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // The signature verified against exactly this tenant's secret: forward the raw
    // payload to the host, tagged for that tenant ONLY.
    let payload =
        serde_json::from_slice::<serde_json::Value>(&body).unwrap_or(serde_json::Value::Null);
    plugin_frame_hub().record_webhook(WebhookDeliveryRecord {
        plugin,
        tenant,
        event: extract_event_type(&headers),
        payload,
    });
    StatusCode::ACCEPTED.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_plugin_protocol::webhook::compute_signature;

    /// The pure verification seam (kept from X2): a valid signature verifies, a
    /// missing one is refused, a tampered body mismatches. Now expressed through the
    /// tenant router with a single default-tenant candidate.
    #[test]
    #[serial_test::parallel(env)]
    fn accepts_valid_rejects_missing_and_tampered() {
        let secret = b"whsec".to_vec();
        let candidates = vec![(DEFAULT_TENANT.to_string(), secret.clone())];
        let body = br#"{"event":"pr.opened"}"#;
        let sig = compute_signature(&secret, body);
        assert_eq!(
            route_to_tenant(&candidates, body, Some(&sig)),
            Some(DEFAULT_TENANT.to_string())
        );
        assert_eq!(route_to_tenant(&candidates, body, None), None);
        assert_eq!(
            route_to_tenant(&candidates, br#"{"event":"tampered"}"#, Some(&sig)),
            None
        );
    }

    /// SECURITY: a webhook signed with tenant A's secret routes to A ALONE; tenant
    /// B (a different secret) is never selected. A payload signed with B's secret
    /// routes to B. A payload signed with an unknown secret routes to neither. This
    /// is the non-leakage proof at the routing seam: HMAC keys the attribution.
    #[test]
    #[serial_test::parallel(env)]
    fn routes_to_the_signing_tenant_only_never_leaks() {
        let a_secret = b"tenant-a-secret".to_vec();
        let b_secret = b"tenant-b-secret".to_vec();
        let candidates = vec![
            ("tenant-a".to_string(), a_secret.clone()),
            ("tenant-b".to_string(), b_secret.clone()),
        ];
        let body = br#"{"action":"opened","number":42}"#;

        let sig_a = compute_signature(&a_secret, body);
        assert_eq!(
            route_to_tenant(&candidates, body, Some(&sig_a)),
            Some("tenant-a".to_string()),
            "a payload signed by A must route to A"
        );

        let sig_b = compute_signature(&b_secret, body);
        assert_eq!(
            route_to_tenant(&candidates, body, Some(&sig_b)),
            Some("tenant-b".to_string()),
            "a payload signed by B must route to B"
        );

        let sig_x = compute_signature(b"outsider-secret", body);
        assert_eq!(
            route_to_tenant(&candidates, body, Some(&sig_x)),
            None,
            "a payload signed by an unknown secret must reach NO tenant"
        );
    }

    /// The event-type header forwarding is forge-agnostic (F3 Round 2): GitHub's
    /// `X-GitHub-Event` (used by both the `github` forge and `github-actions` CI —
    /// e.g. `workflow_run`), GitLab's `X-Gitlab-Event` (`Merge Request Hook`), and
    /// the generic `X-AH-Plugin-Event` are each extracted verbatim so the provider
    /// worker normalizes the right event kind. This is the only server-side change
    /// Round 2 needs — tenant routing + verification are untouched.
    #[test]
    #[serial_test::parallel(env)]
    fn extracts_forge_event_type_header_for_every_provider() {
        use axum::http::HeaderValue;

        let mut gh = HeaderMap::new();
        gh.insert("x-github-event", HeaderValue::from_static("pull_request"));
        assert_eq!(extract_event_type(&gh), "pull_request");

        let mut actions = HeaderMap::new();
        actions.insert("x-github-event", HeaderValue::from_static("workflow_run"));
        assert_eq!(extract_event_type(&actions), "workflow_run");

        let mut gl = HeaderMap::new();
        gl.insert(
            "x-gitlab-event",
            HeaderValue::from_static("Merge Request Hook"),
        );
        assert_eq!(extract_event_type(&gl), "Merge Request Hook");

        let mut generic = HeaderMap::new();
        generic.insert("x-ah-plugin-event", HeaderValue::from_static("custom"));
        assert_eq!(extract_event_type(&generic), "custom");

        // No forge header ⇒ empty (the provider drops it as unmodeled).
        assert_eq!(extract_event_type(&HeaderMap::new()), "");
    }

    /// Full handler: env-configured per-tenant secrets, a valid signature is
    /// forwarded to the hub (202) tagged with the SIGNING tenant only; a tampered
    /// signature is refused (401) and NOTHING is forwarded. Serialized against the
    /// process-wide hub + env, so this test owns those for its duration.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn verified_webhook_is_forwarded_unverified_is_not() {
        let _env = crate::test_env::EnvSnapshot::take();
        use axum::http::HeaderValue;

        // Drain any residue so the assertions see only this test's deliveries.
        let _ = plugin_frame_hub().drain_webhooks();

        // Enable the framework + configure DISTINCT per-tenant secrets for `github`.
        std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
        std::env::set_var(
            "AH_PLUGIN_WEBHOOK_SECRETS_GITHUB",
            r#"{"tenant-a":"secret-a","tenant-b":"secret-b"}"#,
        );

        let body = br#"{"action":"opened","pull_request":{"number":7}}"#;

        // A payload signed with tenant B's secret, carrying the GitHub event header.
        let sig_b = compute_signature(b"secret-b", body);
        let mut headers = HeaderMap::new();
        headers.insert(
            WEBHOOK_SIGNATURE_HEADER,
            HeaderValue::from_str(&sig_b).unwrap(),
        );
        headers.insert("x-github-event", HeaderValue::from_static("pull_request"));

        let resp = handle_plugin_webhook(
            Path("github".to_string()),
            headers.clone(),
            Bytes::from_static(body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);

        let delivered = plugin_frame_hub().drain_webhooks();
        assert_eq!(delivered.len(), 1, "the verified webhook must be forwarded");
        let d = &delivered[0];
        assert_eq!(d.plugin, "github");
        assert_eq!(d.tenant, "tenant-b", "forwarded ONLY to the signing tenant");
        assert_eq!(d.event, "pull_request");
        assert_eq!(d.payload["action"], "opened");

        // A tampered signature (wrong secret) is refused and NOTHING is forwarded.
        let bad_sig = compute_signature(b"not-a-real-secret", body);
        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(
            WEBHOOK_SIGNATURE_HEADER,
            HeaderValue::from_str(&bad_sig).unwrap(),
        );
        bad_headers.insert("x-github-event", HeaderValue::from_static("pull_request"));
        let resp = handle_plugin_webhook(
            Path("github".to_string()),
            bad_headers,
            Bytes::from_static(body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(
            plugin_frame_hub().drain_webhooks().is_empty(),
            "an unverified webhook must NOT be forwarded"
        );

        std::env::remove_var("AH_EXPERIMENTAL_PLUGINS");
        std::env::remove_var("AH_PLUGIN_WEBHOOK_SECRETS_GITHUB");
    }
}
