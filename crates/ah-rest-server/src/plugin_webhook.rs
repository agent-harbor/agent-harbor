// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The experimental plugin inbound webhook route: `POST /extras/{plugin}/webhook`.
//!
//! This is the thin `ah-rest-server` seam for the Plugin Framework `webhook`
//! capability (X2). The heavy lifting — HMAC-SHA256 signature verification — lives
//! in the fast, unit-tested [`ah_plugin_protocol::webhook`] module; this file only
//! wires an axum handler that gates on `experimental.plugins`, resolves the
//! plugin's webhook secret from host config, verifies the signature, and maps the
//! result to an HTTP status. Everything is inert unless the framework is enabled.
//!
//! See `specs/Public/Plugin-Framework.md` §"Host Capabilities".

use ah_plugin_protocol::webhook::{WEBHOOK_SIGNATURE_HEADER, WebhookError, verify_signature};
use axum::{
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

/// Whether the Plugin Framework is enabled in the host's merged config
/// (`experimental.plugins`). Resolved the same way the extras handlers resolve
/// config, so the REST surface and the CLI never diverge.
fn plugins_enabled_from_host_config() -> bool {
    let paths = config_core::paths::discover_paths(None);
    let json = config_core::load_all(&paths, None)
        .map(|r| r.json)
        .unwrap_or(serde_json::Value::Null);
    ah_plugin_protocol::gate::plugins_enabled(&json)
}

/// Resolve a plugin's webhook secret from host config
/// (`experimental.plugins.webhookSecrets.<plugin>`), falling back to the
/// `AH_PLUGIN_WEBHOOK_SECRET_<PLUGIN>` environment variable. Returns `None` when
/// the plugin has no configured secret (→ the route 404s, revealing nothing).
fn resolve_plugin_webhook_secret(plugin: &str) -> Option<Vec<u8>> {
    let paths = config_core::paths::discover_paths(None);
    if let Ok(loaded) = config_core::load_all(&paths, None) {
        if let Some(secret) = loaded
            .json
            .get("experimental")
            .and_then(|e| e.get("plugins"))
            .and_then(|p| p.get("webhookSecrets"))
            .and_then(|s| s.get(plugin))
            .and_then(|v| v.as_str())
        {
            return Some(secret.as_bytes().to_vec());
        }
    }
    let env_key = format!(
        "AH_PLUGIN_WEBHOOK_SECRET_{}",
        plugin.to_uppercase().replace('-', "_")
    );
    std::env::var(env_key).ok().map(String::into_bytes)
}

/// `POST /extras/{plugin}/webhook` — verify an inbound, signed webhook for a
/// plugin. Returns `202 Accepted` on a valid signature, `401 Unauthorized` on a
/// missing/invalid one, and `404 Not Found` when the framework is disabled or the
/// plugin has no configured secret (so a probe cannot enumerate plugins).
pub async fn handle_plugin_webhook(
    Path(plugin): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !plugins_enabled_from_host_config() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(secret) = resolve_plugin_webhook_secret(&plugin) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let signature = headers.get(WEBHOOK_SIGNATURE_HEADER).and_then(|v| v.to_str().ok());
    match evaluate(&secret, &body, signature) {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(_) => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// Pure verification seam: gate the signature header presence and delegate to the
/// shared HMAC verifier. Split out so it is unit-testable without an HTTP stack.
fn evaluate(secret: &[u8], body: &[u8], signature: Option<&str>) -> Result<(), WebhookError> {
    let header = signature.ok_or(WebhookError::MissingSignature)?;
    verify_signature(secret, body, header)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_plugin_protocol::webhook::compute_signature;

    #[test]
    fn accepts_valid_rejects_missing_and_tampered() {
        let secret = b"whsec";
        let body = br#"{"event":"pr.opened"}"#;
        let sig = compute_signature(secret, body);
        assert!(evaluate(secret, body, Some(&sig)).is_ok());
        assert_eq!(
            evaluate(secret, body, None),
            Err(WebhookError::MissingSignature)
        );
        assert_eq!(
            evaluate(secret, br#"{"event":"tampered"}"#, Some(&sig)),
            Err(WebhookError::Mismatch)
        );
    }
}
