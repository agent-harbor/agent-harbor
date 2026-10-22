// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mock provider's CLI-token consent page and organization-identifying
//! probe (Credential-Automation M20 chunk 3, the hermetic counterpart of the
//! CDP-attached consent mint in `specs/Credential-Minting-and-Sync.md` §
//! "CDP-Attached Consent Mint (CM3)").
//!
//! A real provider shows an already-signed-in user a consent page for a
//! CLI-token grant. This module plays that provider:
//!
//! * `GET /consent/token` — for a browser carrying an accepted session cookie
//!   (the ones declared with `POST /api/soft-credentials`) it renders the
//!   consent page: `data-testid` hooks `consent-account` and one
//!   `consent-approve` button inside a real `<form method=post>`. Without an
//!   accepted cookie it renders `consent-login-required` instead.
//! * `POST /consent/token` — the approval. For an accepted cookie it issues a
//!   fresh invented token (`sk-ant-oat01-mock-…`) for that cookie's account and
//!   renders it in `issued-token`; without one it renders the login-required
//!   page and issues nothing.
//! * `POST /v1/messages` (see [`crate::inference`]) answers a token issued here
//!   with `200` and the `anthropic-organization-id` header of the account it
//!   was issued to, so the uniqueness probe can tell two accounts apart.
//! * `POST /api/consent/script` declares each account's organization and the
//!   page [`ConsentVariant`]; `GET /api/consent/state` reports approvals,
//!   issues and probes per account (and a SHA-256 of each issued token, never
//!   the token), so a test can check that what the CLI sealed is what the
//!   provider issued.
//!
//! Everything is invented; no secret leaves the process except the issued
//! token in the page the browser is meant to read.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::AppState;

/// How the consent page misbehaves, to exercise the driver's fail-closed paths.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsentVariant {
    /// The contract page: sign-in state, one approve button, the issued token.
    #[default]
    Normal,
    /// A page with none of the contract hooks (a redesign, an interstitial).
    Unexpected,
    /// Two approve buttons: the target of a click would be ambiguous.
    AmbiguousApprove,
    /// The approval is accepted but no token is ever shown.
    NoToken,
    /// The approval is answered with a token-shaped refusal text, not a token.
    MalformedToken,
    /// The provider refuses the grant (`consent-error`).
    Refuse,
}

/// `POST /api/consent/script` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConsentScript {
    /// Account → the invented organization identifier its tokens belong to.
    #[serde(default)]
    pub orgs: BTreeMap<String, String>,
    /// The page behavior.
    #[serde(default)]
    pub variant: ConsentVariant,
}

/// What `GET /api/consent/state` reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentReport {
    /// Consent pages served to a signed-in browser.
    pub pages_served: u64,
    /// Approvals received (signed-in `POST /consent/token`).
    pub approvals: u64,
    /// Tokens issued per account.
    pub issued: BTreeMap<String, u64>,
    /// Lower-case hex SHA-256 of each token issued, per account.
    pub issued_sha256: BTreeMap<String, Vec<String>>,
    /// Probes (`POST /v1/messages`) answered with an issued token, per account.
    pub probes: BTreeMap<String, u64>,
}

/// The consent fixture's state.
#[derive(Debug, Default)]
pub(crate) struct ConsentState {
    script: ConsentScript,
    /// Issued token → the account it belongs to.
    tokens: BTreeMap<String, String>,
    report: ConsentReport,
    sequence: u64,
}

impl ConsentState {
    pub(crate) fn set_script(&mut self, script: ConsentScript) {
        self.script = script;
        self.tokens.clear();
        self.report = ConsentReport::default();
    }

    pub(crate) fn report_snapshot(&self) -> ConsentReport {
        self.report.clone()
    }

    /// The `(account, organization)` an issued token authenticates, counting
    /// the probe.
    pub(crate) fn probe(&mut self, token: &str) -> Option<(String, Option<String>)> {
        let account = self.tokens.get(token)?.clone();
        *self.report.probes.entry(account.clone()).or_default() += 1;
        let org = self.script.orgs.get(&account).cloned();
        Some((account, org))
    }
}

fn page(body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>Authorize CLI access</title></head><body>{body}</body></html>"
    ))
}

fn login_required() -> Response {
    page(
        "<h1 data-testid=\"consent-login-required\">Sign in to continue</h1>\
         <p>Your session has ended.</p>",
    )
    .into_response()
}

fn consent_page(account: &str, variant: ConsentVariant) -> Response {
    if variant == ConsentVariant::Unexpected {
        return page("<h1>We are making improvements</h1><p>Please check back soon.</p>")
            .into_response();
    }
    let second = if variant == ConsentVariant::AmbiguousApprove {
        "<button data-testid=\"consent-approve\" type=\"submit\">Authorize (again)</button>"
    } else {
        ""
    };
    page(&format!(
        "<h1>Authorize CLI access</h1>\
         <p>Signed in as <span data-testid=\"consent-account\">{account}</span></p>\
         <form method=\"post\" action=\"/consent/token\">\
         <button data-testid=\"consent-approve\" type=\"submit\">Authorize</button>{second}\
         </form>"
    ))
    .into_response()
}

fn digest_hex(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `GET /consent/token`.
pub(crate) async fn consent_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(account) = crate::soft_probe::cookie_account(&state, &headers) else {
        return login_required();
    };
    let variant = state.with_consent(|consent| {
        consent.report.pages_served += 1;
        consent.script.variant
    });
    consent_page(&account, variant)
}

/// `POST /consent/token`.
pub(crate) async fn consent_post(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(account) = crate::soft_probe::cookie_account(&state, &headers) else {
        return login_required();
    };
    state.with_consent(|consent| {
        consent.report.approvals += 1;
        match consent.script.variant {
            ConsentVariant::Refuse => {
                page("<p data-testid=\"consent-error\">The grant was refused.</p>").into_response()
            }
            ConsentVariant::NoToken => page("<p>Working on it…</p>").into_response(),
            ConsentVariant::MalformedToken => {
                page("<p data-testid=\"issued-token\">not-a-token</p>").into_response()
            }
            _ => {
                consent.sequence += 1;
                let nonce = digest_hex(&format!("{account}:{}", consent.sequence));
                let token = format!(
                    "sk-ant-oat01-mock-{}-{}",
                    &nonce[..16],
                    &digest_hex(&nonce)[..24]
                );
                consent.tokens.insert(token.clone(), account.clone());
                *consent.report.issued.entry(account.clone()).or_default() += 1;
                consent
                    .report
                    .issued_sha256
                    .entry(account.clone())
                    .or_default()
                    .push(digest_hex(&token));
                page(&format!(
                    "<h1>Token issued</h1>\
                     <code data-testid=\"issued-token\">{token}</code>"
                ))
                .into_response()
            }
        }
    })
}

/// `POST /api/consent/script`.
pub(crate) async fn set_script(
    State(state): State<AppState>,
    Json(script): Json<ConsentScript>,
) -> StatusCode {
    state.with_consent(|consent| {
        consent.script = script;
        consent.tokens.clear();
        consent.report = ConsentReport::default();
    });
    StatusCode::NO_CONTENT
}

/// `GET /api/consent/state`.
pub(crate) async fn report(State(state): State<AppState>) -> Response {
    let report = state.with_consent(|consent| consent.report.clone());
    ([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response()
}
