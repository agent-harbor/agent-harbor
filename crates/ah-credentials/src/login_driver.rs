// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser login-flow automation (M2), Claude-first.
//!
//! This module generalizes the credential *refresh* adapter in [`crate::claude`]
//! (which exchanges a rotating refresh token over HTTP) into a reusable
//! **login-driver** that completes a provider's interactive login and captures
//! the credential it mints. The pipeline is `navigate → login → (challenge hook,
//! stubbed for M3) → capture`.
//!
//! The driver is transport-agnostic so the *same* flow can run under two
//! backends:
//!
//! * a real GUI Chromium via the Playwright cred-harness
//!   (`webui/e2e-tests/cred-harness/`) — the vendor-facing browser; and
//! * an in-process [`HttpLoginTransport`] (reqwest) that performs the exact
//!   navigate → submit → follow-redirect → scrape a browser performs, used for
//!   hermetic Rust tests against the M0 mock (`ah-cred-test-server`).
//!
//! # Claude — the first concrete adapter
//!
//! [`ClaudeSetupTokenAdapter`] drives the ONE-time interactive login that mints
//! a ~1-year `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token`). The captured
//! token is stored as a **shared** [`CredentialKind::LongLivedIssuedToken`]
//! (one fleet-wide vault object, exempt from per-executor lineage; see M1
//! [`crate::kind`]/[`crate::storage`]) via [`store_shared_setup_token`], and is
//! decryptable on any other executor via [`read_shared_setup_token`]. Re-running
//! the flow ([`login_and_store`] / [`relogin_recover`]) is the canonical recovery
//! action on expiry / 401.
//!
//! Non-Claude providers (Codex/Grok/Copilot/Cursor/Gemini) and the hardened
//! real-Chrome anti-detection posture are **deferred** to a later M2 pass — the
//! abstraction is intentionally provider-generic so they slot in without a
//! rewrite.

use std::future::Future;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::config::CredentialsConfig;
use crate::crypto::{decrypt_credential_data, encrypt_credential_data};
use crate::error::{Error, Result};
use crate::kind::{CredentialKind, ExecutorId};
use crate::storage;
use crate::types::AgentSoftware;

/// The environment variable Claude Code reads for a headless setup-token.
pub const CLAUDE_SETUP_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// The conflicting API-key variable that takes precedence over the setup-token
/// and must therefore be unset when the setup-token is projected.
pub const CLAUDE_CONFLICTING_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// A single fetched page: its final URL (after redirects) and its HTML body.
///
/// Both transports return this so the adapter logic (locating a challenge or a
/// minted token) is identical whether a GUI browser or an in-process HTTP client
/// produced the bytes.
#[derive(Debug, Clone)]
pub struct PageDocument {
    /// The URL the transport ended on after following any redirects.
    pub final_url: String,
    /// The HTML body of the resulting page.
    pub html: String,
}

impl PageDocument {
    /// Extract the inner text of the first element carrying
    /// `data-testid="<id>"`.
    ///
    /// The mock's login pages expose stable `data-testid` hooks (the same ones
    /// the Playwright harness clicks), so this is the shared, minimal "locator"
    /// both transports resolve against — no HTML parser dependency required.
    pub fn testid(&self, id: &str) -> Option<String> {
        let needle = format!("data-testid=\"{id}\"");
        let start = self.html.find(&needle)?;
        // Advance to the end of the opening tag that carries the attribute.
        let after_attr = start + needle.len();
        let gt = self.html[after_attr..].find('>')? + after_attr + 1;
        let close = self.html[gt..].find('<')? + gt;
        Some(self.html[gt..close].trim().to_string())
    }

    /// Does the page carry an element with this `data-testid`?
    pub fn has_testid(&self, id: &str) -> bool {
        self.html.contains(&format!("data-testid=\"{id}\""))
    }
}

/// The abstract browser the login driver runs against.
///
/// A GUI Chromium (Playwright) and an in-process HTTP client are both valid
/// implementations. Implementations MUST follow redirects (the mock uses a
/// 303-style redirect from `POST /{class}/login` to the success/challenge page),
/// exactly as a browser does.
pub trait LoginTransport {
    /// Navigate to `url` (an HTTP GET) and return the resulting page.
    fn navigate(&self, url: &str) -> impl Future<Output = Result<PageDocument>> + Send;

    /// Submit `form` fields to `url` (an HTTP POST), following redirects, and
    /// return the resulting page.
    fn submit_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> impl Future<Output = Result<PageDocument>> + Send;
}

/// A reqwest-backed [`LoginTransport`] that performs the same navigate → submit
/// → follow-redirect → scrape a browser performs, against a loopback mock.
///
/// This is the hermetic Rust-test transport. It is NOT a GUI browser: the
/// vendor-facing, anti-detection real-Chromium path is exercised through the
/// Playwright cred-harness and is deferred hardening in this milestone.
pub struct HttpLoginTransport {
    client: reqwest::Client,
}

impl HttpLoginTransport {
    /// Build a transport that follows redirects like a browser.
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(|e| Error::LoginFlow(format!("failed to build HTTP login transport: {e}")))?;
        Ok(Self { client })
    }
}

impl LoginTransport for HttpLoginTransport {
    async fn navigate(&self, url: &str) -> Result<PageDocument> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| Error::LoginFlow(format!("navigate failed: {e}")))?;
        page_from_response(response).await
    }

    async fn submit_form(&self, url: &str, form: &[(&str, &str)]) -> Result<PageDocument> {
        let response = self
            .client
            .post(url)
            .form(form)
            .send()
            .await
            .map_err(|e| Error::LoginFlow(format!("form submit failed: {e}")))?;
        page_from_response(response).await
    }
}

async fn page_from_response(response: reqwest::Response) -> Result<PageDocument> {
    let final_url = response.url().to_string();
    let status = response.status();
    let html = response
        .text()
        .await
        .map_err(|e| Error::LoginFlow(format!("failed to read login page body: {e}")))?;
    if status.is_server_error() {
        return Err(Error::LoginFlow(format!(
            "login page returned server error {}",
            status.as_u16()
        )));
    }
    Ok(PageDocument { final_url, html })
}

/// A login challenge the flow encountered mid-login (e.g. a TOTP second factor).
///
/// M2 detects the challenge but does not satisfy it: wiring the
/// `AuthenticatorRegistry` in is M3's deliverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginChallenge {
    /// A stable kind tag for the challenge (e.g. `"totp"`).
    pub kind: String,
    /// The URL the challenge must be answered against.
    pub answer_url: String,
}

/// The hook the driver calls when it detects a [`LoginChallenge`].
///
/// The M2 default ([`DeferredChallengeHook`]) fails closed with a clear
/// "handled in M3" error, so a flow that unexpectedly hits a challenge does not
/// silently succeed or hang. M3 replaces it with an authenticator-backed hook.
pub trait ChallengeHook {
    /// Satisfy `challenge`, returning the form fields to submit to its
    /// `answer_url`.
    fn on_challenge(
        &self,
        challenge: &LoginChallenge,
    ) -> impl Future<Output = Result<Vec<(String, String)>>> + Send;
}

/// The M2 challenge hook: records that a challenge was seen and fails closed.
///
/// Deferred to M3 (`AuthenticatorRegistry` wiring). It never fabricates a factor.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeferredChallengeHook;

impl ChallengeHook for DeferredChallengeHook {
    async fn on_challenge(&self, challenge: &LoginChallenge) -> Result<Vec<(String, String)>> {
        Err(Error::LoginFlow(format!(
            "login challenge '{}' detected; unattended-factor handling is deferred to M3",
            challenge.kind
        )))
    }
}

/// A credential captured at the end of a successful login flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCredential {
    /// The provider/agent this credential authenticates.
    pub provider: String,
    /// The captured access/setup token.
    pub access_token: String,
    /// The provider's stated expiry (RFC 3339), when present.
    pub expires_at: Option<String>,
    /// The mock's monotonic mint count (observability; proves a genuine re-mint).
    pub mint_count: Option<u64>,
}

impl CapturedCredential {
    /// Whether this credential is expired relative to `now`.
    ///
    /// A credential with no parseable expiry is treated as **not** expired (a
    /// long-lived issued token legitimately carries a far-future or absent
    /// expiry); callers that require an expiry should check [`Self::expires_at`].
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        match self.parsed_expiry() {
            Some(expiry) => expiry <= now,
            None => false,
        }
    }

    /// The parsed expiry timestamp, when the provider supplied a valid one.
    pub fn parsed_expiry(&self) -> Option<DateTime<Utc>> {
        let raw = self.expires_at.as_deref()?;
        DateTime::parse_from_rfc3339(raw).ok().map(|dt| dt.with_timezone(&Utc))
    }
}

/// The login-page shape for one provider: the mock class it drives and the
/// `data-testid` hooks that locate its form, challenge, and minted token.
///
/// This is the maintainable per-provider contract the milestone calls for; a new
/// provider is a new [`LoginPageContract`] value, not new flow code.
#[derive(Debug, Clone)]
pub struct LoginPageContract {
    /// The mock provider-class path segment (`password`, `oauth`, ...).
    pub class: &'static str,
    /// `data-testid` of the username field, when the class has one.
    pub username_field: Option<&'static str>,
    /// `data-testid` of the password field, when the class has one.
    pub password_field: Option<&'static str>,
    /// `data-testid` of the primary submit control.
    pub submit: &'static str,
    /// `data-testid` that, when present on the post-submit page, signals a
    /// second-factor challenge (M3).
    pub challenge_marker: &'static str,
    /// `data-testid` carrying the minted token on the success page.
    pub token_marker: &'static str,
    /// `data-testid` carrying the token expiry on the success page.
    pub expiry_marker: &'static str,
    /// `data-testid` carrying the mint count on the success page.
    pub mint_count_marker: &'static str,
    /// `data-testid` shown when the provider rejects the login.
    pub error_marker: &'static str,
}

/// A concrete provider login flow.
pub trait LoginAdapter {
    /// The provider/agent name (used to label the captured credential).
    fn provider(&self) -> &'static str;

    /// The login-page contract this adapter drives.
    fn contract(&self) -> &LoginPageContract;

    /// Drive the full flow against `base_url` and return the captured credential.
    fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> impl Future<Output = Result<CapturedCredential>> + Send;
}

/// Claude `setup-token` login adapter — the M2 reference (and first) provider.
///
/// It drives the interactive password login the mock serves for Claude's
/// subscription account, then captures the minted `CLAUDE_CODE_OAUTH_TOKEN`.
#[derive(Debug, Clone)]
pub struct ClaudeSetupTokenAdapter {
    contract: LoginPageContract,
    username: String,
    password: String,
}

impl Default for ClaudeSetupTokenAdapter {
    fn default() -> Self {
        Self::new("subscriber@example.com", "correct horse battery staple")
    }
}

impl ClaudeSetupTokenAdapter {
    /// Construct the adapter with the identity credentials to present.
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            contract: LoginPageContract {
                class: "password",
                username_field: Some("username"),
                password_field: Some("password"),
                submit: "submit",
                challenge_marker: "totp-title",
                token_marker: "minted-token",
                expiry_marker: "token-expiry",
                mint_count_marker: "mint-count",
                error_marker: "login-error",
            },
            username: username.into(),
            password: password.into(),
        }
    }
}

impl LoginAdapter for ClaudeSetupTokenAdapter {
    fn provider(&self) -> &'static str {
        "claude"
    }

    fn contract(&self) -> &LoginPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<CapturedCredential> {
        let contract = &self.contract;
        let base = base_url.trim_end_matches('/');
        let login_url = format!("{base}/{}/login", contract.class);

        // 1. navigate to the login page.
        let page = transport.navigate(&login_url).await?;
        if !page.has_testid("login-title") {
            return Err(Error::LoginFlow(
                "login page did not render the expected sign-in form".to_string(),
            ));
        }

        // 2. login — submit the identity credentials.
        let mut form: Vec<(&str, &str)> = Vec::new();
        if contract.username_field.is_some() {
            form.push(("username", self.username.as_str()));
        }
        if contract.password_field.is_some() {
            form.push(("password", self.password.as_str()));
        }
        let mut page = transport.submit_form(&login_url, &form).await?;

        if page.has_testid(contract.error_marker) {
            return Err(Error::LoginFlow(
                "provider rejected the interactive login".to_string(),
            ));
        }

        // 3. challenge hook (stubbed for M3): if a second factor appears, hand
        //    it to the hook rather than guessing.
        if page.has_testid(contract.challenge_marker) {
            let answer_url = format!("{base}/{}/totp", contract.class);
            let challenge = LoginChallenge {
                kind: "totp".to_string(),
                answer_url: answer_url.clone(),
            };
            let answer = hook.on_challenge(&challenge).await?;
            let answer_refs: Vec<(&str, &str)> =
                answer.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            page = transport.submit_form(&answer_url, &answer_refs).await?;
            if page.has_testid(contract.error_marker) {
                return Err(Error::LoginFlow(
                    "provider rejected the second-factor challenge".to_string(),
                ));
            }
        }

        // 4. capture the minted token.
        let access_token = page.testid(contract.token_marker).ok_or_else(|| {
            Error::LoginFlow("login succeeded but no token was captured".to_string())
        })?;
        if access_token.is_empty() {
            return Err(Error::LoginFlow(
                "login succeeded but the captured token was empty".to_string(),
            ));
        }
        Ok(CapturedCredential {
            provider: self.provider().to_string(),
            access_token,
            expires_at: page.testid(contract.expiry_marker).filter(|s| !s.is_empty()),
            mint_count: page.testid(contract.mint_count_marker).and_then(|s| s.parse().ok()),
        })
    }
}

/// Drive the Claude `setup-token` login and capture the minted token.
///
/// A thin convenience over [`ClaudeSetupTokenAdapter::drive`] with the default
/// identity; call the adapter directly for non-default credentials.
pub async fn capture_setup_token<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
    transport: &T,
    base_url: &str,
    hook: &H,
) -> Result<CapturedCredential> {
    ClaudeSetupTokenAdapter::default().drive(transport, base_url, hook).await
}

/// Build the vault JSON for a captured Claude setup-token.
///
/// The shape (`CLAUDE_CODE_OAUTH_TOKEN` + `token_kind: "setup-token"`) is exactly
/// what M1's [`CredentialKind::classify`] recognizes as a shared
/// [`CredentialKind::LongLivedIssuedToken`], so classification and storage agree.
pub fn setup_token_credential_json(captured: &CapturedCredential) -> Value {
    let mut obj = json!({
        CLAUDE_SETUP_TOKEN_ENV: captured.access_token,
        "token_kind": "setup-token",
    });
    if let Some(expires_at) = &captured.expires_at {
        obj["expires_at"] = Value::String(expires_at.clone());
    }
    if let Some(mint_count) = captured.mint_count {
        obj["mint_count"] = Value::Number(mint_count.into());
    }
    obj
}

/// The environment projection for a captured setup-token.
///
/// Per spec the setup-token is model-requests-only and a set `ANTHROPIC_API_KEY`
/// **takes precedence**, so it must be unset when the token is projected. Each
/// entry is `(var, Some(value))` to set or `(var, None)` to unset.
pub fn setup_token_projection(access_token: &str) -> Vec<(&'static str, Option<String>)> {
    vec![
        (CLAUDE_SETUP_TOKEN_ENV, Some(access_token.to_string())),
        (CLAUDE_CONFLICTING_API_KEY_ENV, None),
    ]
}

/// Encrypt and store a captured setup-token as a SHARED long-lived vault object.
///
/// This is the M1-taxonomy enforcement point for the shareable property: the
/// credential is written as a [`CredentialKind::LongLivedIssuedToken`] with no
/// executor, so [`storage::scoped_credential_file_path`] resolves it to a single
/// fleet-wide path (`keys/{account}/{agent}.enc`) — one object every executor
/// shares, never a per-executor file. The bytes are real AES-256-GCM ciphertext
/// so any executor holding the fleet passphrase decrypts the identical object.
pub async fn store_shared_setup_token(
    config: &CredentialsConfig,
    account: &str,
    captured: &CapturedCredential,
    passphrase: &str,
) -> Result<std::path::PathBuf> {
    // Fail closed if this kind is ever reclassified as executor-scoped: this
    // path exists precisely to keep the setup-token a shared fleet object.
    debug_assert!(
        CredentialKind::LongLivedIssuedToken.is_shared(),
        "the setup-token must be a shared credential kind"
    );
    let json = setup_token_credential_json(captured);
    let ciphertext = encrypt_credential_data(&json, passphrase, None)?;
    storage::write_scoped_credential(
        config,
        account,
        &AgentSoftware::Claude,
        CredentialKind::LongLivedIssuedToken,
        None,
        true,
        &ciphertext,
    )
    .await
}

/// Read and decrypt the SHARED setup-token, as any executor would.
///
/// `executor` is accepted for call-site symmetry but is deliberately IGNORED by
/// the storage path for a shared kind: every executor resolves the SAME object.
/// This is how a "second executor" reads the identical fleet-wide credential.
pub async fn read_shared_setup_token(
    config: &CredentialsConfig,
    account: &str,
    executor: Option<&ExecutorId>,
    passphrase: &str,
) -> Result<Value> {
    let ciphertext = storage::read_scoped_credential(
        config,
        account,
        &AgentSoftware::Claude,
        CredentialKind::LongLivedIssuedToken,
        executor,
        true,
    )
    .await?;
    decrypt_credential_data(&ciphertext, passphrase)
}

/// Resolve the SHARED setup-token vault path for `executor` (shared → identical
/// for every executor). Exposed so callers/tests can assert the one-object
/// property directly.
pub fn shared_setup_token_path(
    config: &CredentialsConfig,
    account: &str,
    executor: Option<&ExecutorId>,
) -> Result<std::path::PathBuf> {
    storage::scoped_credential_file_path(
        config,
        account,
        &AgentSoftware::Claude,
        CredentialKind::LongLivedIssuedToken,
        executor,
        true,
    )
}

/// Run the login flow and store the captured setup-token as a shared credential.
///
/// This is the **canonical action** the milestone calls for: it is used
/// identically for the first mint, for re-minting on expiry/401, and as the
/// re-login recovery action ([`relogin_recover`]). No human input is required
/// beyond the durable identity session the transport already holds.
pub async fn login_and_store<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
    transport: &T,
    base_url: &str,
    hook: &H,
    config: &CredentialsConfig,
    account: &str,
    passphrase: &str,
) -> Result<(std::path::PathBuf, CapturedCredential)> {
    let captured = capture_setup_token(transport, base_url, hook).await?;
    let path = store_shared_setup_token(config, account, &captured, passphrase).await?;
    Ok((path, captured))
}

/// The canonical recovery action: re-run the login flow against the durable
/// identity session and store the freshly minted credential.
///
/// Used to recover from an expired setup-token or a 401-invalidated credential
/// without any human input.
pub async fn relogin_recover<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
    transport: &T,
    base_url: &str,
    hook: &H,
    config: &CredentialsConfig,
    account: &str,
    passphrase: &str,
) -> Result<(std::path::PathBuf, CapturedCredential)> {
    login_and_store(transport, base_url, hook, config, account, passphrase).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testid_extraction_reads_inner_text() {
        let doc = PageDocument {
            final_url: "http://localhost/x".to_string(),
            html: "<code data-testid=\"minted-token\">mock-password-token-1</code>\
                   <span data-testid=\"token-expiry\">2027-01-01T00:00:00+00:00</span>"
                .to_string(),
        };
        assert_eq!(
            doc.testid("minted-token").as_deref(),
            Some("mock-password-token-1")
        );
        assert_eq!(
            doc.testid("token-expiry").as_deref(),
            Some("2027-01-01T00:00:00+00:00")
        );
        assert!(doc.has_testid("minted-token"));
        assert!(doc.testid("absent").is_none());
    }

    #[test]
    fn setup_token_json_classifies_as_shared_long_lived() {
        let captured = CapturedCredential {
            provider: "claude".to_string(),
            access_token: "mock-password-token-1".to_string(),
            expires_at: Some("2027-01-01T00:00:00+00:00".to_string()),
            mint_count: Some(1),
        };
        let json = setup_token_credential_json(&captured);
        assert_eq!(json[CLAUDE_SETUP_TOKEN_ENV], "mock-password-token-1");
        // The stored shape must classify as a SHARED long-lived issued token so
        // the storage path treats it as one fleet-wide object.
        let kind = CredentialKind::classify(&AgentSoftware::Claude, &json);
        assert_eq!(kind, CredentialKind::LongLivedIssuedToken);
        assert!(kind.is_shared());
    }

    #[test]
    fn projection_unsets_conflicting_api_key() {
        let projection = setup_token_projection("mock-password-token-1");
        assert_eq!(
            projection,
            vec![
                (
                    CLAUDE_SETUP_TOKEN_ENV,
                    Some("mock-password-token-1".to_string())
                ),
                (CLAUDE_CONFLICTING_API_KEY_ENV, None),
            ]
        );
    }

    #[test]
    fn expiry_detection_handles_past_future_and_absent() {
        let now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let expired = CapturedCredential {
            provider: "claude".to_string(),
            access_token: "t".to_string(),
            expires_at: Some("2026-05-31T23:00:00+00:00".to_string()),
            mint_count: None,
        };
        assert!(expired.is_expired(now));
        let fresh = CapturedCredential {
            expires_at: Some("2026-06-01T01:00:00+00:00".to_string()),
            ..expired.clone()
        };
        assert!(!fresh.is_expired(now));
        let no_expiry = CapturedCredential {
            expires_at: None,
            ..expired
        };
        assert!(!no_expiry.is_expired(now));
    }
}
