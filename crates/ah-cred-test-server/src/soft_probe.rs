// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Soft-credential acceptance probe + login-ceremony witness (Credential-Automation
//! M15 Tier 2a, hermetic counterpart).
//!
//! The Tier-2a gate (`specs/Credential-Automation.md` §Testing Strategy) proves
//! that cached **soft** credentials — long-lived issued tokens, static keys,
//! opt-in rotating lineages and portable browser-session cookies — still
//! authenticate after they were sealed on one host, relayed blind and
//! materialized on another, **without** any login ceremony. Against real
//! providers that is an authenticated request; hermetically the mock plays the
//! provider:
//!
//! * `POST /api/soft-credentials` declares which invented bearer credentials and
//!   session cookies the mock accepts (the "provider-side" state of an already
//!   logged-in account). Replaces the previous declaration and resets the
//!   per-account probe counts.
//! * `GET /api/whoami` is the authenticated probe: `200 {"authenticated":true,
//!   "account":…,"via":"bearer"|"cookie"}` when the request presents an accepted
//!   credential (`Authorization: Bearer <c>`, `x-api-key: <c>`, or a `Cookie`
//!   header carrying an accepted `name=value` pair), else `401`.
//! * Every request to a login-ceremony surface (`/{class}/login`, `/totp`,
//!   `/email-sent`, `/verify`, `/webauthn`, `/oauth/callback`, `/success`,
//!   `/ceremony`, `/assert-challenge`, `/assert`) is counted by
//!   [`count_login_ceremonies`]; `GET /api/ceremonies` reports the count and the
//!   mint count, so a test can assert that a warm-start path triggered **no**
//!   login ceremony and minted nothing.
//!
//! Presented credentials are only compared, never stored beyond the declared
//! acceptance set, logged or echoed back.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::AppState;

/// One accepted session cookie.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedCookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// The invented account the cookie authenticates.
    pub account: String,
}

/// The soft credentials the mock provider accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftCredentialAcceptance {
    /// Accepted bearer / API-key credential → the invented account it authenticates.
    #[serde(default)]
    pub bearer: BTreeMap<String, String>,
    /// Accepted session cookies.
    #[serde(default)]
    pub cookies: Vec<AcceptedCookie>,
}

/// The mock's probe + ceremony bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct SoftProbeState {
    pub(crate) acceptance: SoftCredentialAcceptance,
    /// Successful probes per account.
    pub(crate) probe_hits: BTreeMap<String, u64>,
    /// Rejected probes (no accepted credential presented).
    pub(crate) probe_rejections: u64,
    /// Requests that reached a login-ceremony surface.
    pub(crate) login_ceremonies: u64,
}

/// What `GET /api/ceremonies` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CeremonyReport {
    /// Requests that reached a login-ceremony surface.
    pub login_ceremonies: u64,
    /// Tokens minted (login success pages + `/api/token`).
    pub mint_count: u64,
    /// Probes that presented no accepted credential.
    pub probe_rejections: u64,
}

/// The path segments (after `/{class}/`) that make up a login ceremony.
const CEREMONY_SURFACES: &[&str] = &[
    "login",
    "totp",
    "email-sent",
    "verify",
    "webauthn",
    "oauth/callback",
    "success",
    "ceremony",
    "assert-challenge",
    "assert",
];

/// True iff `path` is a login-ceremony surface of one of the provider classes.
pub fn is_login_ceremony_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let Some((class, surface)) = rest.split_once('/') else {
        return false;
    };
    crate::PROVIDER_CLASSES.contains(&class) && CEREMONY_SURFACES.contains(&surface)
}

/// Middleware counting every request that reaches a login-ceremony surface.
pub async fn count_login_ceremonies(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if is_login_ceremony_path(request.uri().path()) {
        state.with_soft_probe(|probe| probe.login_ceremonies += 1);
    }
    next.run(request).await
}

/// The credential the request presents as a bearer token or API key.
fn presented_key(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        if let Some(token) = value.strip_prefix("Bearer ") {
            return Some(token.trim().to_string());
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
}

/// Every `name=value` pair of every `Cookie` header.
fn presented_cookies(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect()
}

/// The invented account whose accepted session cookie the request carries, if
/// any (the consent page's notion of "signed in").
pub(crate) fn cookie_account(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let cookies = presented_cookies(headers);
    let scripted = state.with_soft_probe(|probe| {
        probe
            .acceptance
            .cookies
            .iter()
            .find(|accepted| {
                cookies.iter().any(|(n, v)| *n == accepted.name && *v == accepted.value)
            })
            .map(|accepted| accepted.account.clone())
    });
    // A browser that signed in through the mock account pages (the M17
    // enrollment fixture) is signed in here too: one mock provider, one
    // session, so a profile signed in for enrollment can also mint.
    scripted.or_else(|| crate::enrollment::session(state, headers).map(|(_, user)| user))
}

/// `POST /api/soft-credentials`.
pub(crate) async fn set_soft_credentials(
    State(state): State<AppState>,
    Json(acceptance): Json<SoftCredentialAcceptance>,
) -> Json<serde_json::Value> {
    let accepted = acceptance.bearer.len() + acceptance.cookies.len();
    state.set_soft_credentials(acceptance);
    Json(serde_json::json!({ "accepted": accepted }))
}

/// `GET /api/whoami` — the authenticated probe.
pub(crate) async fn whoami(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let key = presented_key(&headers);
    let cookies = presented_cookies(&headers);
    let matched = state.with_soft_probe(|probe| {
        let by_key = key
            .as_ref()
            .and_then(|k| probe.acceptance.bearer.get(k))
            .map(|account| (account.clone(), "bearer"));
        let matched = by_key.or_else(|| {
            probe
                .acceptance
                .cookies
                .iter()
                .find(|accepted| {
                    cookies.iter().any(|(n, v)| *n == accepted.name && *v == accepted.value)
                })
                .map(|accepted| (accepted.account.clone(), "cookie"))
        });
        match &matched {
            Some((account, _)) => *probe.probe_hits.entry(account.clone()).or_default() += 1,
            None => probe.probe_rejections += 1,
        }
        matched
    });
    match matched {
        Some((account, via)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "authenticated": true, "account": account, "via": via })),
        )
            .into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "authenticated": false })),
        )
            .into_response(),
    }
}

/// `GET /api/ceremonies`.
pub(crate) async fn ceremonies(State(state): State<AppState>) -> Json<CeremonyReport> {
    Json(state.ceremony_report())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceremony_paths_are_recognised() {
        assert!(is_login_ceremony_path("/password/login"));
        assert!(is_login_ceremony_path("/oauth/oauth/callback"));
        assert!(is_login_ceremony_path("/webauthn/assert"));
        assert!(!is_login_ceremony_path("/api/whoami"));
        assert!(!is_login_ceremony_path("/api/token"));
        assert!(!is_login_ceremony_path("/unknown/login"));
        assert!(!is_login_ceremony_path("/healthz"));
    }

    #[test]
    fn cookie_header_pairs_are_split() {
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "a=1; session=xyz ;b=2".parse().unwrap());
        let pairs = presented_cookies(&headers);
        assert!(pairs.contains(&("session".to_string(), "xyz".to_string())));
        assert_eq!(pairs.len(), 3);
    }
}
