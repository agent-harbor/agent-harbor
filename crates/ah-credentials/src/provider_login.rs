// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser login-flow automation for the non-Claude providers (Credential-
//! Automation M2).
//!
//! [`crate::login_driver`] holds the transport-agnostic pieces and the Claude
//! `setup-token` adapter. This module extends the same
//! `navigate → login → challenge-hook → capture` pipeline to the other
//! providers, one [`ProviderLoginAdapter`] each:
//!
//! | Adapter | Provider | What one login captures | Kind ([`CredentialKind`]) |
//! | ------- | -------- | ----------------------- | ------------------------- |
//! | [`CodexLoginAdapter`] | OpenAI / ChatGPT, for Codex | the `auth.json` OAuth login | `RotatingToken`, per executor |
//! | [`GrokLoginAdapter`] | xAI, for Grok Build | the `auth.json` OpenID Connect login | `RotatingToken`, per executor |
//! | [`GeminiLoginAdapter`] | Google, for Gemini CLI | the CLI `oauth_creds.json` login **and** the signed-in browser session | `LongLivedIssuedToken` (shared) and `BrowserSession` (per executor) |
//! | [`CopilotPatAdapter`] | GitHub, for Copilot CLI | a fine-grained personal access token with only `Copilot Requests` | `LongLivedIssuedToken`, shared |
//! | [`CursorApiKeyAdapter`] | Cursor | a dashboard API key (`CURSOR_API_KEY`) | `LongLivedIssuedToken`, shared |
//! | [`CursorNativeLoginAdapter`] | Cursor | the CLI "native login" access and refresh tokens | `RotatingToken`, per executor |
//!
//! The kinds follow M1's taxonomy ([`crate::kind`]); [`store_provider_capture`]
//! refuses to store a capture whose declared kind disagrees with
//! [`CredentialKind::classify_deep`] on its payload, so the storage path and the
//! classifier cannot drift apart.
//!
//! # One step engine, per-provider contracts
//!
//! Real sign-ins differ in how many steps they take, not in kind. A
//! [`ProviderPageContract`] names the `data-testid` hooks of each step page and
//! the form-field names, and [`ProviderLoginRunner`] drives whatever page it is
//! on: an identifier step, a password step (or one combined form), a second
//! factor, an account chooser, an OAuth consent page. It submits each form to
//! the `action` the page itself names, together with the page's hidden fields
//! (flow ids, anti-forgery tokens), as a browser does. Adding a provider is a
//! new contract value and a capture step, not new flow code.
//!
//! # What fails closed
//!
//! * A **second factor** is handed to the [`ChallengeHook`]; the runner never
//!   invents one. Which factors exist and how they are enrolled is M17's and
//!   M3's; the default [`DeferredChallengeHook`] refuses.
//! * A **consent page** is approved only when it names the client the adapter
//!   started, and lists no scope outside [`ConsentPolicy::allowed_scopes`].
//! * An OAuth redirect is accepted only for the registered redirect URI with the
//!   `state` the adapter generated (RFC 6749 section 10.12).
//! * Discovery endpoints must be on the origin the adapter was pointed at, so a
//!   tampered discovery document cannot redirect the credentials elsewhere.
//! * A page the vendor uses to refuse an automated browser stops the run
//!   ([`ProviderPageContract::flagged_marker`]); no signal is faked here.
//! * **Google is escalation-first.** [`GeminiLoginAdapter`] never types a Google
//!   credential. If the browser is not signed in it asks the operator, through
//!   [`OperatorEscalation`], to sign in themselves in a real window, then
//!   captures the session and the CLI login that the signed-in browser can
//!   grant without a password.
//!
//! # Secrets
//!
//! A [`ProviderCapture`] holds secrets; its `Debug` shows only which top-level
//! keys the payload has. [`Identity`] redacts its password the same way.
//!
//! # Production note
//!
//! The same adapters run against any [`LoginTransport`]. The hermetic tests use
//! [`crate::login_driver::HttpLoginTransport`] against the vendor fixtures of
//! `ah-cred-test-server`; the real-Chromium counterparts are
//! [`crate::cdp_login::CdpLoginTransport`] (run by `ah credentials login`) and the
//! Playwright cred-harness. Pointing an adapter at a real vendor is a live step, taken by
//! the operator at their own workstation (see the milestone's NEEDS-LIVE notes).

use std::future::Future;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::CredentialsConfig;
use crate::crypto::{decrypt_credential_data, encrypt_credential_data};
use crate::error::{Error, Result};
use crate::kind::{CredentialKind, ExecutorId};
use crate::login_driver::{
    ChallengeHook, LoginChallenge, LoginTransport, PageDocument, SessionCookie,
};
use crate::storage;
use crate::types::AgentSoftware;

/// The most pages one login may walk through before the runner gives up.
const MAX_STEPS: usize = 12;

/// The environment variable Copilot CLI reads for a headless token.
pub const COPILOT_TOKEN_ENV: &str = "COPILOT_GITHUB_TOKEN";

/// The environment variable Cursor's CLI reads for a headless API key.
pub const CURSOR_API_KEY_ENV: &str = "CURSOR_API_KEY";

/// The one permission a Copilot token is minted with.
pub const COPILOT_REQUESTS_PERMISSION: &str = "copilot_requests";

// ---------------------------------------------------------------------------
// Contract
// ---------------------------------------------------------------------------

/// The page shape of one provider's sign-in: the `data-testid` hooks of each
/// step page and the names of the form fields the steps submit.
///
/// [`ProviderPageContract::standard`] is the contract the hermetic vendor
/// fixtures implement. A real vendor whose markup differs gets its own value of
/// this struct, found by the live survey the milestone's NEEDS-LIVE notes
/// describe; the step engine does not change.
#[derive(Debug, Clone)]
pub struct ProviderPageContract {
    /// The provider key (`openai`, `xai`, `google`, `github`, `cursor`).
    pub provider: &'static str,
    /// Title hook of the identifier-only step.
    pub identifier_step: &'static str,
    /// Title hook of the password-only step.
    pub password_step: &'static str,
    /// Title hook of the combined identifier-and-password form.
    pub combined_step: &'static str,
    /// Title hook of the second-factor step.
    pub challenge_step: &'static str,
    /// Title hook of the account chooser.
    pub chooser_step: &'static str,
    /// Hook on each account the chooser lists.
    pub chooser_account: &'static str,
    /// Title hook of the OAuth consent page.
    pub consent_step: &'static str,
    /// Hook naming the requesting client on the consent page.
    pub consent_client: &'static str,
    /// Hook on each scope the consent page lists.
    pub consent_scope: &'static str,
    /// Hook shown when the provider rejects a submission.
    pub error_marker: &'static str,
    /// Hook of the page a vendor shows to an automated browser it refuses.
    pub flagged_marker: &'static str,
    /// Name of the identifier field.
    pub email_field: &'static str,
    /// Name of the password field.
    pub password_field: &'static str,
    /// Name of the chooser's account field.
    pub account_field: &'static str,
    /// Name of the consent decision field and the value that approves.
    pub decision_field: (&'static str, &'static str),
}

impl ProviderPageContract {
    /// The contract of the hermetic vendor fixtures for `provider`.
    pub fn standard(provider: &'static str) -> Self {
        Self {
            provider,
            identifier_step: "identifier-title",
            password_step: "password-title",
            combined_step: "signin-title",
            challenge_step: "totp-title",
            chooser_step: "chooser-title",
            chooser_account: "chooser-account",
            consent_step: "consent-title",
            consent_client: "consent-client",
            consent_scope: "consent-scope",
            error_marker: "login-error",
            flagged_marker: "automation-flagged",
            email_field: "email",
            password_field: "password",
            account_field: "account",
            decision_field: ("decision", "allow"),
        }
    }
}

/// The sign-in identity an adapter presents. The password is redacted from
/// `Debug`.
#[derive(Clone)]
pub struct Identity {
    /// The account identifier (an email address).
    pub email: String,
    /// The account password.
    pub password: String,
}

impl Identity {
    /// An identity from its two parts.
    pub fn new(email: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            email: email.into(),
            password: password.into(),
        }
    }
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("email", &self.email)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// What a consent page may ask before the runner approves it.
#[derive(Debug, Clone)]
pub struct ConsentPolicy {
    /// The client the consent page must name (the CLI the adapter acts for).
    pub expected_client: String,
    /// The scopes the consent page may list. A scope outside the set, or an
    /// empty list, is refused.
    pub allowed_scopes: Vec<String>,
}

impl ConsentPolicy {
    /// A policy for `expected_client` and `allowed_scopes`.
    pub fn new(
        expected_client: impl Into<String>,
        allowed_scopes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            expected_client: expected_client.into(),
            allowed_scopes: allowed_scopes.into_iter().map(Into::into).collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Step engine
// ---------------------------------------------------------------------------

/// Drives whatever sign-in page the browser is on to a caller-defined end page.
pub struct ProviderLoginRunner<'a, T, H> {
    contract: &'a ProviderPageContract,
    identity: &'a Identity,
    consent: &'a ConsentPolicy,
    /// The account the chooser must select; `None` accepts a chooser that lists
    /// exactly one account.
    chooser_account: Option<&'a str>,
    /// Whether the runner may type the identity at an identifier or password step.
    /// A runner built without credentials stops with [`Error::OperatorLoginRequired`]
    /// at one (Google is escalation-first).
    may_type_credentials: bool,
    transport: &'a T,
    hook: &'a H,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageStep {
    Identifier,
    Password,
    Combined,
    Challenge,
    Chooser,
    Consent,
}

impl PageStep {
    fn name(self) -> &'static str {
        match self {
            Self::Identifier => "identifier",
            Self::Password => "password",
            Self::Combined => "sign-in",
            Self::Challenge => "second-factor",
            Self::Chooser => "account-chooser",
            Self::Consent => "consent",
        }
    }
}

impl<'a, T: LoginTransport + Sync, H: ChallengeHook + Sync> ProviderLoginRunner<'a, T, H> {
    /// A runner over `transport` and `hook`.
    pub fn new(
        contract: &'a ProviderPageContract,
        identity: &'a Identity,
        consent: &'a ConsentPolicy,
        transport: &'a T,
        hook: &'a H,
    ) -> Self {
        Self {
            contract,
            identity,
            consent,
            chooser_account: None,
            may_type_credentials: true,
            transport,
            hook,
        }
    }

    /// Never type the identity: stop at a sign-in step instead of answering it.
    pub fn without_credentials(mut self) -> Self {
        self.may_type_credentials = false;
        self
    }

    /// Require the account chooser to select `account`.
    pub fn with_chooser_account(mut self, account: &'a str) -> Self {
        self.chooser_account = Some(account);
        self
    }

    fn detect(&self, page: &PageDocument) -> Option<PageStep> {
        let c = self.contract;
        [
            (c.challenge_step, PageStep::Challenge),
            (c.consent_step, PageStep::Consent),
            (c.chooser_step, PageStep::Chooser),
            (c.combined_step, PageStep::Combined),
            (c.password_step, PageStep::Password),
            (c.identifier_step, PageStep::Identifier),
        ]
        .into_iter()
        .find(|(marker, _)| page.has_testid(marker))
        .map(|(_, step)| step)
    }

    /// Submit the first form of `page` with its hidden fields plus `fields`.
    async fn submit(
        &self,
        page: &PageDocument,
        fields: Vec<(String, String)>,
    ) -> Result<PageDocument> {
        let action = page.form_action().ok_or_else(|| {
            Error::LoginFlow("the sign-in page has no form to submit".to_string())
        })?;
        let mut all: Vec<(String, String)> = page
            .hidden_fields()
            .into_iter()
            .filter(|(name, _)| !fields.iter().any(|(given, _)| given == name))
            .collect();
        all.extend(fields);
        let refs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.transport.submit_form(&action, &refs).await
    }

    /// Walk the pages from `page` until `done` accepts one.
    ///
    /// Fails closed on a refused submission, a flagged browser, a page that is
    /// not one of the contract's steps, the same step twice in a row, and
    /// [`MAX_STEPS`] pages without reaching the end.
    pub async fn run_until(
        &self,
        mut page: PageDocument,
        done: &(dyn Fn(&PageDocument) -> bool + Sync),
    ) -> Result<PageDocument> {
        let mut previous: Option<PageStep> = None;
        for _ in 0..MAX_STEPS {
            if done(&page) {
                return Ok(page);
            }
            if page.has_testid(self.contract.flagged_marker) {
                return Err(Error::LoginFlow(
                    "the provider flagged the browser as automated and refused the sign-in"
                        .to_string(),
                ));
            }
            let Some(step) = self.detect(&page) else {
                return Err(Error::LoginFlow(
                    "the page is not one of the sign-in steps this provider's contract names"
                        .to_string(),
                ));
            };
            if page.has_testid(self.contract.error_marker) {
                return Err(Error::LoginFlow(format!(
                    "the provider rejected the {} step",
                    step.name()
                )));
            }
            if previous == Some(step) {
                return Err(Error::LoginFlow(format!(
                    "the {} step was shown again without an error; refusing to loop",
                    step.name()
                )));
            }
            previous = Some(step);
            page = self.advance(&page, step).await?;
        }
        Err(Error::LoginFlow(format!(
            "the sign-in did not finish within {MAX_STEPS} pages"
        )))
    }

    async fn advance(&self, page: &PageDocument, step: PageStep) -> Result<PageDocument> {
        let c = self.contract;
        // A runner that must not type a credential must not answer a second
        // factor either: a one-time code is a credential for the same account.
        if !self.may_type_credentials
            && matches!(
                step,
                PageStep::Identifier
                    | PageStep::Password
                    | PageStep::Combined
                    | PageStep::Challenge
            )
        {
            return Err(Error::OperatorLoginRequired(
                "the provider asked for a sign-in this adapter must not type".to_string(),
            ));
        }
        match step {
            PageStep::Identifier => {
                self.submit(
                    page,
                    vec![(c.email_field.into(), self.identity.email.clone())],
                )
                .await
            }
            PageStep::Password => {
                self.submit(
                    page,
                    vec![(c.password_field.into(), self.identity.password.clone())],
                )
                .await
            }
            PageStep::Combined => {
                self.submit(
                    page,
                    vec![
                        (c.email_field.into(), self.identity.email.clone()),
                        (c.password_field.into(), self.identity.password.clone()),
                    ],
                )
                .await
            }
            PageStep::Challenge => {
                let answer_url = page.form_action().ok_or_else(|| {
                    Error::LoginFlow("the second-factor page has no form to answer".to_string())
                })?;
                let challenge = LoginChallenge {
                    kind: "totp".to_string(),
                    answer_url,
                };
                // The hook decides whether a factor is available; nothing here
                // fabricates one.
                let answer = self.hook.on_challenge(&challenge).await?;
                self.submit(page, answer).await
            }
            PageStep::Chooser => {
                let accounts = page.testids(c.chooser_account);
                let chosen = match self.chooser_account {
                    Some(wanted) if accounts.iter().any(|a| a == wanted) => wanted.to_string(),
                    Some(_) => {
                        return Err(Error::LoginFlow(
                            "the account chooser does not list the expected account".to_string(),
                        ));
                    }
                    None if accounts.len() == 1 => accounts[0].clone(),
                    None => {
                        return Err(Error::LoginFlow(
                            "the account chooser is ambiguous and no account was specified"
                                .to_string(),
                        ));
                    }
                };
                self.submit(page, vec![(c.account_field.into(), chosen)]).await
            }
            PageStep::Consent => {
                self.check_consent(page)?;
                self.submit(
                    page,
                    vec![(c.decision_field.0.into(), c.decision_field.1.into())],
                )
                .await
            }
        }
    }

    fn check_consent(&self, page: &PageDocument) -> Result<()> {
        let client = page.testid(self.contract.consent_client).unwrap_or_default();
        if client != self.consent.expected_client {
            return Err(Error::LoginFlow(
                "the consent page names a client other than the one this login started; \
                 not approving"
                    .to_string(),
            ));
        }
        let scopes = page.testids(self.contract.consent_scope);
        if scopes.is_empty()
            || scopes
                .iter()
                .any(|scope| !self.consent.allowed_scopes.iter().any(|ok| ok == scope))
        {
            return Err(Error::LoginFlow(
                "the consent page requests scopes outside the allowed set; not approving"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// OAuth authorization code + PKCE
// ---------------------------------------------------------------------------

/// A PKCE challenge pair (RFC 7636) and the `state` of one authorization request.
#[derive(Clone)]
pub struct Pkce {
    verifier: String,
    challenge: String,
    state: String,
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pkce").field("verifier", &"<redacted>").finish()
    }
}

fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

impl Pkce {
    /// A fresh verifier (256 random bits), its S256 challenge and a `state`.
    pub fn generate() -> Self {
        let verifier = random_token(32);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
            state: random_token(16),
        }
    }

    /// The `state` the redirect must echo.
    pub fn state(&self) -> &str {
        &self.state
    }

    /// The S256 `code_challenge` sent with the authorization request.
    pub fn challenge(&self) -> &str {
        &self.challenge
    }

    /// The `code_verifier` the code exchange presents. Callers must not log
    /// it.
    pub(crate) fn verifier(&self) -> &str {
        &self.verifier
    }
}

impl Drop for Pkce {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.verifier.zeroize();
    }
}

/// The OAuth client an adapter acts for.
#[derive(Debug, Clone)]
pub struct OAuthClient {
    /// The registered client id.
    pub client_id: String,
    /// The registered loopback redirect URI.
    pub redirect_uri: String,
    /// The requested scopes, space separated.
    pub scope: String,
}

impl OAuthClient {
    /// The authorization request URL at `endpoint`.
    pub fn authorize_url(&self, endpoint: &str, pkce: &Pkce) -> Result<String> {
        let mut url = url::Url::parse(endpoint)
            .map_err(|e| Error::LoginFlow(format!("invalid authorization endpoint: {e}")))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", &self.scope)
            .append_pair("state", &pkce.state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url.into())
    }

    /// `true` when `page` is the redirect to this client's redirect URI: the
    /// same origin and the same path, whatever the query. A string prefix test
    /// would accept `http://localhost:1455.attacker.test/` for the registered
    /// `http://localhost:1455` (RFC 6749 section 3.1.2.3 asks for an exact
    /// match of the registered URI).
    pub fn is_redirect(&self, page: &PageDocument) -> bool {
        match (
            url::Url::parse(&page.final_url),
            url::Url::parse(&self.redirect_uri),
        ) {
            (Ok(landed), Ok(registered)) => {
                landed.origin() == registered.origin() && landed.path() == registered.path()
            }
            _ => false,
        }
    }

    /// The authorization code a redirect carried, after checking that it is the
    /// registered redirect, carries no error, and echoes `pkce`'s `state`.
    pub fn authorization_code(&self, page: &PageDocument, pkce: &Pkce) -> Result<String> {
        if !self.is_redirect(page) {
            return Err(Error::LoginFlow(
                "the login did not end at the registered redirect URI".to_string(),
            ));
        }
        if let Some(error) = page.query_param("error") {
            return Err(Error::LoginFlow(format!(
                "the authorization was refused ({error})"
            )));
        }
        if page.query_param("state").as_deref() != Some(pkce.state.as_str()) {
            return Err(Error::LoginFlow(
                "the authorization redirect carried the wrong state; discarding the code"
                    .to_string(),
            ));
        }
        page.query_param("code").filter(|code| !code.is_empty()).ok_or_else(|| {
            Error::LoginFlow("the authorization redirect carried no code".to_string())
        })
    }

    /// Redeem `code` at `token_endpoint` with `pkce`'s verifier.
    pub async fn exchange_code<T: LoginTransport + Sync>(
        &self,
        transport: &T,
        token_endpoint: &str,
        pkce: &Pkce,
        code: &str,
    ) -> Result<Value> {
        let page = transport
            .submit_form(
                token_endpoint,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &self.redirect_uri),
                    ("client_id", &self.client_id),
                    ("code_verifier", &pkce.verifier),
                ],
            )
            .await?;
        let body: Value = serde_json::from_str(&page.html)
            .map_err(|_| Error::LoginFlow("the token endpoint did not answer with JSON".into()))?;
        if let Some(error) = body.get("error").and_then(Value::as_str) {
            return Err(Error::LoginFlow(format!(
                "the token endpoint refused the authorization code ({error})"
            )));
        }
        for required in ["access_token", "refresh_token"] {
            if body.get(required).and_then(Value::as_str).is_none_or(str::is_empty) {
                return Err(Error::LoginFlow(format!(
                    "the token response carried no {required}"
                )));
            }
        }
        Ok(body)
    }
}

/// `true` when `a` and `b` have the same scheme, host and port.
fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

fn str_field<'v>(body: &'v Value, name: &str) -> Result<&'v str> {
    body.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::LoginFlow(format!("the token response carried no {name}")))
}

fn expiry_after(body: &Value) -> Option<String> {
    let seconds = body.get("expires_in").and_then(Value::as_i64)?;
    Some((Utc::now() + Duration::seconds(seconds)).to_rfc3339())
}

// ---------------------------------------------------------------------------
// Capture + storage
// ---------------------------------------------------------------------------

/// One reusable credential or session captured by a login.
#[derive(Clone)]
pub struct ProviderCapture {
    /// The provider key the login ran against.
    pub provider: &'static str,
    /// The agent the credential is stored for.
    pub agent: AgentSoftware,
    /// The kind it is stored as (decides shared or per-executor).
    pub kind: CredentialKind,
    /// The provider's stated expiry (RFC 3339), when it gave one.
    pub expires_at: Option<String>,
    payload: Value,
}

impl ProviderCapture {
    fn new(
        provider: &'static str,
        agent: AgentSoftware,
        kind: CredentialKind,
        expires_at: Option<String>,
        payload: Value,
    ) -> Self {
        Self {
            provider,
            agent,
            kind,
            expires_at,
            payload,
        }
    }

    /// The vault JSON (secrets): what [`store_provider_capture`] seals.
    pub fn payload(&self) -> &Value {
        &self.payload
    }

    /// Whether the credential is expired at `now`. A capture with no parseable
    /// expiry is not expired.
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at
            .as_deref()
            .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
            .is_some_and(|expiry| expiry.with_timezone(&Utc) <= now)
    }
}

impl std::fmt::Debug for ProviderCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&String> =
            self.payload.as_object().map(|o| o.keys().collect()).unwrap_or_default();
        f.debug_struct("ProviderCapture")
            .field("provider", &self.provider)
            .field("agent", &self.agent.cli_arg())
            .field("kind", &self.kind)
            .field("expires_at", &self.expires_at)
            .field("payload_keys", &keys)
            .finish()
    }
}

/// A capture and where it was sealed.
#[derive(Debug, Clone)]
pub struct StoredCapture {
    /// The vault object's path.
    pub path: PathBuf,
    /// What was stored.
    pub capture: ProviderCapture,
}

/// Seal `capture` as the vault object its kind decides.
///
/// A shared kind lands at the one fleet-wide path whatever `executor` says; an
/// executor-scoped kind needs `executor` and lands under it, and a missing one is
/// [`Error::ScopeViolation`] (M1), never a fall back to a shared object.
/// Refuses a capture whose declared kind disagrees with the classifier.
pub async fn store_provider_capture(
    config: &CredentialsConfig,
    account: &str,
    capture: &ProviderCapture,
    executor: Option<&ExecutorId>,
    passphrase: &str,
) -> Result<PathBuf> {
    let classified = CredentialKind::classify_deep(&capture.agent, capture.payload());
    if classified != capture.kind {
        return Err(Error::LoginFlow(format!(
            "the captured {} credential is declared {} but classifies as {}; not storing",
            capture.provider,
            capture.kind.as_str(),
            classified.as_str()
        )));
    }
    let ciphertext = encrypt_credential_data(capture.payload(), passphrase, None)?;
    storage::write_scoped_credential(
        config,
        account,
        &capture.agent,
        capture.kind,
        executor,
        true,
        &ciphertext,
    )
    .await
}

/// Read and decrypt a stored capture, as the executor it is scoped to (or any
/// executor, for a shared kind).
pub async fn read_provider_credential(
    config: &CredentialsConfig,
    account: &str,
    agent: &AgentSoftware,
    kind: CredentialKind,
    executor: Option<&ExecutorId>,
    passphrase: &str,
) -> Result<Value> {
    let ciphertext =
        storage::read_scoped_credential(config, account, agent, kind, executor, true).await?;
    decrypt_credential_data(&ciphertext, passphrase)
}

// ---------------------------------------------------------------------------
// Adapter trait
// ---------------------------------------------------------------------------

/// A concrete provider login flow.
pub trait ProviderLoginAdapter {
    /// The provider key (`openai`, `xai`, ...).
    fn provider(&self) -> &'static str;

    /// The login-page contract this adapter drives.
    fn contract(&self) -> &ProviderPageContract;

    /// Drive the full flow against `base_url` and return what it captured,
    /// primary credential first.
    fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> impl Future<Output = Result<Vec<ProviderCapture>>> + Send;
}

/// Where a login's captures are sealed: the vault, the account, the executor
/// the executor-scoped captures belong to, and the fleet passphrase. Grouped so
/// the store/recover entry points take one target instead of four loose strings.
#[derive(Clone, Copy)]
pub struct VaultTarget<'a> {
    /// The credentials configuration (vault location).
    pub config: &'a CredentialsConfig,
    /// The account the captures belong to.
    pub account: &'a str,
    /// The executor for executor-scoped captures; shared captures ignore it.
    pub executor: Option<&'a ExecutorId>,
    /// The fleet vault passphrase.
    pub passphrase: &'a str,
}

impl<'a> VaultTarget<'a> {
    /// A target for `account` in the vault `config` describes.
    pub fn new(
        config: &'a CredentialsConfig,
        account: &'a str,
        executor: Option<&'a ExecutorId>,
        passphrase: &'a str,
    ) -> Self {
        Self {
            config,
            account,
            executor,
            passphrase,
        }
    }
}

impl std::fmt::Debug for VaultTarget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultTarget")
            .field("account", &self.account)
            .field("executor", &self.executor)
            .field("passphrase", &"<redacted>")
            .finish()
    }
}

/// Run `adapter`'s login and seal everything it captured.
///
/// This is the canonical action for the first login and for re-login on
/// expiry/401 alike ([`relogin_recover_provider`]). Scope is checked for every
/// capture before any is written, so a missing executor cannot leave half a
/// login stored.
pub async fn login_and_store_provider<A, T, H>(
    adapter: &A,
    transport: &T,
    base_url: &str,
    hook: &H,
    target: &VaultTarget<'_>,
) -> Result<Vec<StoredCapture>>
where
    A: ProviderLoginAdapter + Sync,
    T: LoginTransport + Sync,
    H: ChallengeHook + Sync,
{
    let captures = adapter.drive(transport, base_url, hook).await?;
    if captures.is_empty() {
        return Err(Error::LoginFlow(format!(
            "the {} login captured nothing",
            adapter.provider()
        )));
    }
    for capture in &captures {
        if capture.kind.requires_executor_scope() && target.executor.is_none() {
            return Err(Error::ScopeViolation(format!(
                "the {} login captured an executor-scoped {} credential and no executor was given",
                capture.provider,
                capture.kind.as_str()
            )));
        }
    }
    let mut stored = Vec::with_capacity(captures.len());
    for capture in captures {
        let path = store_provider_capture(
            target.config,
            target.account,
            &capture,
            target.executor,
            target.passphrase,
        )
        .await?;
        stored.push(StoredCapture { path, capture });
    }
    Ok(stored)
}

/// The canonical recovery action: re-run the login against the durable identity
/// session and replace the stored credential(s).
pub async fn relogin_recover_provider<A, T, H>(
    adapter: &A,
    transport: &T,
    base_url: &str,
    hook: &H,
    target: &VaultTarget<'_>,
) -> Result<Vec<StoredCapture>>
where
    A: ProviderLoginAdapter + Sync,
    T: LoginTransport + Sync,
    H: ChallengeHook + Sync,
{
    login_and_store_provider(adapter, transport, base_url, hook, target).await
}

fn join(base_url: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

// ---------------------------------------------------------------------------
// Codex / ChatGPT (OpenAI)
// ---------------------------------------------------------------------------

/// OpenAI sign-in for Codex: the OAuth authorization-code flow `codex login`
/// runs, identifier step then password step, consent, redirect to the CLI's
/// loopback listener, code exchange.
///
/// The login is a rotating-refresh-token lineage with reuse detection
/// (`specs/Credential-Automation-Discovery.md` D1), so the capture is a
/// [`CredentialKind::RotatingToken`] that is stored per executor and never
/// applied onto another one.
#[derive(Debug, Clone)]
pub struct CodexLoginAdapter {
    contract: ProviderPageContract,
    identity: Identity,
    oauth: OAuthClient,
    consent: ConsentPolicy,
}

impl CodexLoginAdapter {
    /// Replace the consent policy (tighten what the consent page may ask).
    pub fn with_consent_policy(mut self, consent: ConsentPolicy) -> Self {
        self.consent = consent;
        self
    }

    /// The adapter for the CLI that listens on `redirect_uri` and is registered
    /// as `client_id`.
    pub fn new(identity: Identity, client_id: &str, redirect_uri: &str) -> Self {
        let scopes = ["openid", "profile", "offline_access"];
        Self {
            contract: ProviderPageContract::standard("openai"),
            identity,
            oauth: OAuthClient {
                client_id: client_id.to_string(),
                redirect_uri: redirect_uri.to_string(),
                scope: scopes.join(" "),
            },
            consent: ConsentPolicy::new("Codex CLI", scopes),
        }
    }
}

impl ProviderLoginAdapter for CodexLoginAdapter {
    fn provider(&self) -> &'static str {
        "openai"
    }

    fn contract(&self) -> &ProviderPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<Vec<ProviderCapture>> {
        let pkce = Pkce::generate();
        let authorize = self
            .oauth
            .authorize_url(&join(base_url, "vendor/openai/oauth/authorize"), &pkce)?;
        let token_endpoint = join(base_url, "vendor/openai/oauth/token");

        let first = transport.navigate(&authorize).await?;
        let runner = ProviderLoginRunner::new(
            &self.contract,
            &self.identity,
            &self.consent,
            transport,
            hook,
        );
        let landed = runner.run_until(first, &|page| self.oauth.is_redirect(page)).await?;
        let code = self.oauth.authorization_code(&landed, &pkce)?;
        let tokens = self.oauth.exchange_code(transport, &token_endpoint, &pkce, &code).await?;

        // The `auth.json` shape Codex reads (`tokens.*` plus `last_refresh`).
        let payload = json!({
            "OPENAI_API_KEY": Value::Null,
            "tokens": {
                "id_token": str_field(&tokens, "id_token")?,
                "access_token": str_field(&tokens, "access_token")?,
                "refresh_token": str_field(&tokens, "refresh_token")?,
                "account_id": tokens.get("account_id").cloned().unwrap_or(Value::Null),
            },
            "last_refresh": Utc::now().to_rfc3339(),
        });
        Ok(vec![ProviderCapture::new(
            "openai",
            AgentSoftware::Codex,
            CredentialKind::RotatingToken,
            expiry_after(&tokens),
            payload,
        )])
    }
}

// ---------------------------------------------------------------------------
// Grok (xAI)
// ---------------------------------------------------------------------------

/// xAI sign-in for Grok Build (`grok login`): OpenID Connect discovery, then the
/// authorization-code flow with one combined credentials form, consent, redirect
/// and code exchange.
///
/// The target is xAI's official `grok` CLI (Grok Build; `auth.x.ai`,
/// `$GROK_HOME/auth.json`), not the API-key-only community CLI (see the D1
/// resolution in `specs/Agent-Subscription-Auth.md`). The `auth.json` entry is
/// keyed `<issuer>::<client-id>` as `specs/3rd-Party-Agents/Grok-Build.md`
/// records; the login rotates, so it is a per-executor
/// [`CredentialKind::RotatingToken`].
#[derive(Debug, Clone)]
pub struct GrokLoginAdapter {
    contract: ProviderPageContract,
    identity: Identity,
    oauth: OAuthClient,
    consent: ConsentPolicy,
}

impl GrokLoginAdapter {
    /// The adapter for the CLI that listens on `redirect_uri` and is registered
    /// as `client_id`.
    pub fn new(identity: Identity, client_id: &str, redirect_uri: &str) -> Self {
        let scopes = ["openid", "profile", "email", "offline_access"];
        Self {
            contract: ProviderPageContract::standard("xai"),
            identity,
            oauth: OAuthClient {
                client_id: client_id.to_string(),
                redirect_uri: redirect_uri.to_string(),
                scope: scopes.join(" "),
            },
            consent: ConsentPolicy::new("Grok CLI", scopes),
        }
    }
}

impl ProviderLoginAdapter for GrokLoginAdapter {
    fn provider(&self) -> &'static str {
        "xai"
    }

    fn contract(&self) -> &ProviderPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<Vec<ProviderCapture>> {
        // Discovery: the endpoints come from the issuer, but only on the origin
        // the adapter was pointed at.
        let discovery_url = join(base_url, "vendor/xai/.well-known/openid-configuration");
        let discovery_page = transport.navigate(&discovery_url).await?;
        let discovery: Value = serde_json::from_str(&discovery_page.html).map_err(|_| {
            Error::LoginFlow("the OpenID Connect discovery document is not JSON".to_string())
        })?;
        let issuer = str_field(&discovery, "issuer")?.to_string();
        let authorization_endpoint = str_field(&discovery, "authorization_endpoint")?.to_string();
        let token_endpoint = str_field(&discovery, "token_endpoint")?.to_string();
        for endpoint in [&issuer, &authorization_endpoint, &token_endpoint] {
            if !same_origin(endpoint, base_url) {
                return Err(Error::LoginFlow(
                    "the discovery document names an endpoint on a different origin; \
                     refusing to send credentials there"
                        .to_string(),
                ));
            }
        }

        let pkce = Pkce::generate();
        let authorize = self.oauth.authorize_url(&authorization_endpoint, &pkce)?;
        let first = transport.navigate(&authorize).await?;
        let runner = ProviderLoginRunner::new(
            &self.contract,
            &self.identity,
            &self.consent,
            transport,
            hook,
        );
        let landed = runner.run_until(first, &|page| self.oauth.is_redirect(page)).await?;
        let code = self.oauth.authorization_code(&landed, &pkce)?;
        let tokens = self.oauth.exchange_code(transport, &token_endpoint, &pkce, &code).await?;

        let expires_at = expiry_after(&tokens);
        let now = Utc::now().to_rfc3339();
        let entry = json!({
            "key": str_field(&tokens, "access_token")?,
            "auth_mode": "oidc",
            "refresh_token": str_field(&tokens, "refresh_token")?,
            "expires_at": expires_at,
            "create_time": now,
            "user_id": tokens.get("user_id").cloned().unwrap_or(Value::Null),
            "email": tokens.get("email").cloned().unwrap_or(Value::Null),
            "oidc_issuer": issuer,
            "oidc_client_id": self.oauth.client_id,
        });
        let mut payload = serde_json::Map::new();
        payload.insert(format!("{issuer}::{}", self.oauth.client_id), entry);
        Ok(vec![ProviderCapture::new(
            "xai",
            AgentSoftware::Grok,
            CredentialKind::RotatingToken,
            expires_at,
            Value::Object(payload),
        )])
    }
}

// ---------------------------------------------------------------------------
// Gemini (Google): escalation-first
// ---------------------------------------------------------------------------

/// Why the operator is being asked to sign in themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationReason {
    /// The browser is not signed in to Google.
    SignInRequired,
    /// Google refused the automated browser, so even the page needs a real one.
    AutomationRefused,
}

/// A request for the operator to sign in in a real browser window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationRequest {
    /// The provider key.
    pub provider: &'static str,
    /// Why automation cannot continue.
    pub reason: EscalationReason,
    /// The page to sign in at.
    pub url: String,
}

/// How an adapter asks the operator to complete a sign-in it must not automate.
///
/// The production implementation opens the visible window of the escalation
/// surface (M6) on the browser profile the transport drives and returns once
/// the operator says they are done; it never reads what the operator typed.
pub trait OperatorEscalation {
    /// Ask the operator to sign in at `request.url` in the real browser, and
    /// return when they have finished.
    fn request_operator_login(
        &self,
        request: &EscalationRequest,
    ) -> impl Future<Output = Result<()>> + Send;
}

/// The default escalation: nobody is available, so fail closed with the typed
/// [`Error::OperatorLoginRequired`] a caller turns into a durable login request.
#[derive(Debug, Default, Clone, Copy)]
pub struct RefuseEscalation;

impl OperatorEscalation for RefuseEscalation {
    async fn request_operator_login(&self, request: &EscalationRequest) -> Result<()> {
        Err(Error::OperatorLoginRequired(format!(
            "{} sign-in needs the operator in a real browser ({:?})",
            request.provider, request.reason
        )))
    }
}

/// Google sign-in for Gemini CLI. Google is escalation-first: the adapter never
/// types a Google credential and never answers a Google challenge.
///
/// 1. Open the account page. Signed in: read the account (it must be the
///    expected one). Not signed in, or refused as automated: ask the operator
///    through [`OperatorEscalation`], then look again; still not signed in is
///    [`Error::OperatorLoginRequired`].
/// 2. With the operator-established session, run the Gemini CLI's OAuth
///    authorization-code flow. A signed-in browser needs no password: the
///    account chooser and consent page are the only steps.
/// 3. Capture two things: the CLI login (`oauth_creds.json`) and the browser
///    session cookies. Google's refresh token is reused unchanged on every
///    refresh, so the CLI login is a shared
///    [`CredentialKind::LongLivedIssuedToken`]. A session carrying a
///    device-bound cookie is recorded as such and is never migrated (M7).
#[derive(Debug, Clone)]
pub struct GeminiLoginAdapter<E> {
    contract: ProviderPageContract,
    oauth: OAuthClient,
    consent: ConsentPolicy,
    expected_account: String,
    escalation: E,
}

impl<E> GeminiLoginAdapter<E> {
    /// The escalation channel the adapter asks the operator through.
    pub fn escalation(&self) -> &E {
        &self.escalation
    }

    /// The adapter for the operator's `expected_account`.
    pub fn new(
        expected_account: impl Into<String>,
        client_id: &str,
        redirect_uri: &str,
        escalation: E,
    ) -> Self {
        let scopes = ["cloud-platform", "userinfo.email", "userinfo.profile"];
        Self {
            contract: ProviderPageContract::standard("google"),
            oauth: OAuthClient {
                client_id: client_id.to_string(),
                redirect_uri: redirect_uri.to_string(),
                scope: scopes.join(" "),
            },
            consent: ConsentPolicy::new("Gemini CLI", scopes),
            expected_account: expected_account.into(),
            escalation,
        }
    }
}

/// A cookie whose name carries a device-bound-session marker (mirrors the
/// session-migration policy: `DBSC`, `device_bound`, `device-bound`).
fn cookie_is_device_bound(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("dbsc") || lower.contains("device_bound") || lower.contains("device-bound")
}

fn session_payload(cookies: &[SessionCookie], origin: &str) -> Value {
    let device_bound: Vec<&str> = cookies
        .iter()
        .filter(|c| cookie_is_device_bound(&c.name))
        .map(|c| c.name.as_str())
        .collect();
    json!({
        "cookies": cookies.iter().map(|c| json!({
            "name": c.name,
            "value": c.value,
            "domain": c.domain,
            "path": c.path,
            "secure": c.secure,
            "http_only": c.http_only,
            "expires": c.expires.map(|e| e.to_rfc3339()),
        })).collect::<Vec<_>>(),
        "origins": [origin],
        "device_bound": !device_bound.is_empty(),
        "device_bound_cookies": device_bound,
        "captured_at": Utc::now().to_rfc3339(),
    })
}

impl<E: OperatorEscalation + Sync> GeminiLoginAdapter<E> {
    /// The account the browser is signed in as, escalating once to the operator
    /// when it is not signed in.
    async fn ensure_signed_in<T: LoginTransport + Sync>(
        &self,
        transport: &T,
        base_url: &str,
    ) -> Result<String> {
        let signin_url = join(base_url, "vendor/google/signin");
        for attempt in 0..2 {
            let page = transport.navigate(&signin_url).await?;
            if let Some(account) = page.testid("account-chip") {
                if account != self.expected_account {
                    return Err(Error::LoginFlow(
                        "the browser is signed in to a different account than the one \
                         requested; not capturing it"
                            .to_string(),
                    ));
                }
                return Ok(account);
            }
            let reason = if page.has_testid(self.contract.flagged_marker) {
                EscalationReason::AutomationRefused
            } else if page.has_testid(self.contract.identifier_step)
                || page.has_testid(self.contract.password_step)
                || page.has_testid(self.contract.combined_step)
            {
                EscalationReason::SignInRequired
            } else {
                return Err(Error::LoginFlow(
                    "the Google account page is in a state the contract does not know".to_string(),
                ));
            };
            if attempt == 1 {
                return Err(Error::OperatorLoginRequired(
                    "the operator did not complete the Google sign-in".to_string(),
                ));
            }
            self.escalation
                .request_operator_login(&EscalationRequest {
                    provider: "google",
                    reason,
                    url: signin_url.clone(),
                })
                .await?;
        }
        unreachable!("the loop returns on both attempts")
    }
}

impl<E: OperatorEscalation + Sync> ProviderLoginAdapter for GeminiLoginAdapter<E> {
    fn provider(&self) -> &'static str {
        "google"
    }

    fn contract(&self) -> &ProviderPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<Vec<ProviderCapture>> {
        let account = self.ensure_signed_in(transport, base_url).await?;

        let pkce = Pkce::generate();
        let authorize = self
            .oauth
            .authorize_url(&join(base_url, "vendor/google/oauth/authorize"), &pkce)?;
        let first = transport.navigate(&authorize).await?;
        // The session is established, so the flow must be chooser then consent.
        // A sign-in page here means the session did not hold; this adapter has
        // no identity to type, so the runner would stop on it by construction.
        if first.has_testid(self.contract.identifier_step)
            || first.has_testid(self.contract.password_step)
            || first.has_testid(self.contract.combined_step)
        {
            return Err(Error::OperatorLoginRequired(
                "Google asked for a sign-in again after the operator signed in".to_string(),
            ));
        }
        // No password is ever typed, so the identity is a placeholder that no
        // step this flow reaches reads.
        let no_identity = Identity::new(String::new(), String::new());
        let runner =
            ProviderLoginRunner::new(&self.contract, &no_identity, &self.consent, transport, hook)
                .without_credentials()
                .with_chooser_account(&account);
        let landed = runner.run_until(first, &|page| self.oauth.is_redirect(page)).await?;
        let code = self.oauth.authorization_code(&landed, &pkce)?;
        let tokens = self
            .oauth
            .exchange_code(
                transport,
                &join(base_url, "vendor/google/oauth/token"),
                &pkce,
                &code,
            )
            .await?;

        // `oauth_creds.json` as Gemini CLI writes it.
        let expires_in = tokens.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
        let expiry_ms = (Utc::now() + Duration::seconds(expires_in)).timestamp_millis();
        let creds = json!({
            "access_token": str_field(&tokens, "access_token")?,
            "refresh_token": str_field(&tokens, "refresh_token")?,
            "id_token": tokens.get("id_token").cloned().unwrap_or(Value::Null),
            "scope": tokens.get("scope").cloned().unwrap_or(Value::Null),
            "token_type": "Bearer",
            "expiry_date": expiry_ms,
        });
        // Access tokens are short; the refresh token is the credential and has
        // no expiry of its own, so the capture carries none.
        let oauth_capture = ProviderCapture::new(
            "google",
            AgentSoftware::Gemini,
            CredentialKind::LongLivedIssuedToken,
            None,
            creds,
        );

        let origin = url::Url::parse(base_url)
            .map(|u| u.origin().ascii_serialization())
            .map_err(|e| Error::LoginFlow(format!("invalid base URL: {e}")))?;
        let cookies = transport.session_cookies();
        if cookies.is_empty() {
            return Err(Error::LoginFlow(
                "the signed-in browser holds no cookies to capture".to_string(),
            ));
        }
        let session_capture = ProviderCapture::new(
            "google",
            AgentSoftware::Gemini,
            CredentialKind::BrowserSession,
            None,
            session_payload(&cookies, &origin),
        );
        Ok(vec![oauth_capture, session_capture])
    }
}

// ---------------------------------------------------------------------------
// Copilot (GitHub): fine-grained PAT with `Copilot Requests`
// ---------------------------------------------------------------------------

/// GitHub sign-in that mints a fine-grained personal access token holding only
/// the `Copilot Requests` permission, for Copilot CLI (`COPILOT_GITHUB_TOKEN`).
///
/// The flow is multi-step: the credentials form, an optional second factor,
/// "sudo mode" password re-entry in front of the token page, then the token form
/// (name, lifetime, permission). The token is shown once; the adapter reads it
/// from the result page and refuses a token that lists any permission but
/// `copilot_requests`, so a form that drifted to broader scopes cannot mint an
/// over-privileged credential. The lifetime is the organization policy's to cap
/// (up to a year); the expiry the page reports is what is recorded.
#[derive(Debug, Clone)]
pub struct CopilotPatAdapter {
    contract: ProviderPageContract,
    identity: Identity,
    token_name: String,
    expiration_days: u32,
}

impl CopilotPatAdapter {
    /// An adapter that mints a token called `token_name` valid for up to
    /// `expiration_days`.
    pub fn new(identity: Identity, token_name: impl Into<String>, expiration_days: u32) -> Self {
        Self {
            contract: ProviderPageContract::standard("github"),
            identity,
            token_name: token_name.into(),
            expiration_days,
        }
    }
}

impl ProviderLoginAdapter for CopilotPatAdapter {
    fn provider(&self) -> &'static str {
        "github"
    }

    fn contract(&self) -> &ProviderPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<Vec<ProviderCapture>> {
        let consent = ConsentPolicy::new("", Vec::<String>::new());
        let runner =
            ProviderLoginRunner::new(&self.contract, &self.identity, &consent, transport, hook);
        let first = transport
            .navigate(&join(
                base_url,
                "vendor/github/settings/personal-access-tokens/new",
            ))
            .await?;
        let form = runner.run_until(first, &|page| page.has_testid("pat-form-title")).await?;
        if !form.has_testid("pat-permission-copilot-requests") {
            return Err(Error::LoginFlow(
                "the token form no longer offers the Copilot Requests permission".to_string(),
            ));
        }

        let days = self.expiration_days.to_string();
        let result = {
            let action = form.form_action().ok_or_else(|| {
                Error::LoginFlow("the token page has no form to submit".to_string())
            })?;
            let mut fields: Vec<(String, String)> = form.hidden_fields();
            fields.push(("name".into(), self.token_name.clone()));
            fields.push(("expiration_days".into(), days));
            // Only the one permission is requested; the broader checkboxes stay
            // off by being absent from the submission.
            fields.push(("permission_copilot_requests".into(), "on".into()));
            let refs: Vec<(&str, &str)> =
                fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            transport.submit_form(&action, &refs).await?
        };

        let token = result.testid("pat-token").filter(|t| !t.is_empty()).ok_or_else(|| {
            Error::LoginFlow("the token was not created or not shown".to_string())
        })?;
        let permissions = result.testids("pat-permission");
        if permissions != [COPILOT_REQUESTS_PERMISSION] {
            return Err(Error::LoginFlow(
                "the created token holds permissions other than Copilot Requests; \
                 not storing it"
                    .to_string(),
            ));
        }
        let expires_at = result.testid("pat-expiry").filter(|e| !e.is_empty());
        let mut payload = json!({
            COPILOT_TOKEN_ENV: token,
            "token_kind": "issued-token",
            "permissions": permissions,
        });
        if let Some(expires_at) = &expires_at {
            payload["expires_at"] = Value::String(expires_at.clone());
        }
        Ok(vec![ProviderCapture::new(
            "github",
            AgentSoftware::Copilot,
            CredentialKind::LongLivedIssuedToken,
            expires_at,
            payload,
        )])
    }
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

/// Cursor sign-in that creates a dashboard API key (`CURSOR_API_KEY`), the
/// headless credential the Cursor CLI reads. The key is shown once on the
/// creation page and is stored as a shared long-lived issued token.
#[derive(Debug, Clone)]
pub struct CursorApiKeyAdapter {
    contract: ProviderPageContract,
    identity: Identity,
    key_name: String,
}

impl CursorApiKeyAdapter {
    /// An adapter that creates a key called `key_name`.
    pub fn new(identity: Identity, key_name: impl Into<String>) -> Self {
        Self {
            contract: ProviderPageContract::standard("cursor"),
            identity,
            key_name: key_name.into(),
        }
    }
}

impl ProviderLoginAdapter for CursorApiKeyAdapter {
    fn provider(&self) -> &'static str {
        "cursor"
    }

    fn contract(&self) -> &ProviderPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<Vec<ProviderCapture>> {
        let consent = ConsentPolicy::new("", Vec::<String>::new());
        let runner =
            ProviderLoginRunner::new(&self.contract, &self.identity, &consent, transport, hook);
        let first = transport.navigate(&join(base_url, "vendor/cursor/dashboard/api-keys")).await?;
        let keys_page = runner.run_until(first, &|page| page.has_testid("api-keys-title")).await?;
        let action = keys_page
            .form_action()
            .ok_or_else(|| Error::LoginFlow("the API keys page has no form".to_string()))?;
        let mut fields: Vec<(String, String)> = keys_page.hidden_fields();
        fields.push(("name".into(), self.key_name.clone()));
        let refs: Vec<(&str, &str)> =
            fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let created = transport.submit_form(&action, &refs).await?;
        let key = created
            .testid("api-key-token")
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::LoginFlow("the API key was not created or not shown".into()))?;
        Ok(vec![ProviderCapture::new(
            "cursor",
            AgentSoftware::CursorCli,
            CredentialKind::LongLivedIssuedToken,
            None,
            json!({
                CURSOR_API_KEY_ENV: key,
                "token_kind": "issued-token",
                "key_name": self.key_name,
            }),
        )])
    }
}

/// Cursor sign-in for the CLI's "native login": the CLI opens a browser page
/// with a PKCE challenge and a device uuid, the signed-in user approves, and the
/// CLI polls for its tokens with the verifier. The adapter plays both halves.
///
/// The tokens carry a refresh token and rotation is undocumented
/// ([`crate::kind::RefreshTokenSemantics::of`] keeps Cursor rotating), so the
/// capture is a per-executor [`CredentialKind::RotatingToken`]. Prefer
/// [`CursorApiKeyAdapter`] where a key is available: it is shareable.
#[derive(Debug, Clone)]
pub struct CursorNativeLoginAdapter {
    contract: ProviderPageContract,
    identity: Identity,
    consent: ConsentPolicy,
    /// How many times to poll for the approved tokens, and how long between polls.
    polls: (u32, std::time::Duration),
}

impl CursorNativeLoginAdapter {
    /// The adapter for the operator's `identity`.
    pub fn new(identity: Identity) -> Self {
        Self {
            contract: ProviderPageContract::standard("cursor"),
            identity,
            consent: ConsentPolicy::new("Cursor CLI", ["agent:run"]),
            polls: (20, std::time::Duration::from_millis(50)),
        }
    }

    /// Poll `attempts` times, `interval` apart, for the approved tokens.
    pub fn with_polling(mut self, attempts: u32, interval: std::time::Duration) -> Self {
        self.polls = (attempts, interval);
        self
    }
}

impl ProviderLoginAdapter for CursorNativeLoginAdapter {
    fn provider(&self) -> &'static str {
        "cursor"
    }

    fn contract(&self) -> &ProviderPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<Vec<ProviderCapture>> {
        let verifier = random_token(32);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let uuid = random_token(16);

        let mut open = url::Url::parse(&join(base_url, "vendor/cursor/loginDeepControl"))
            .map_err(|e| Error::LoginFlow(format!("invalid base URL: {e}")))?;
        open.query_pairs_mut()
            .append_pair("challenge", &challenge)
            .append_pair("uuid", &uuid)
            .append_pair("mode", "login");
        let first = transport.navigate(open.as_str()).await?;
        let runner = ProviderLoginRunner::new(
            &self.contract,
            &self.identity,
            &self.consent,
            transport,
            hook,
        );
        let approved = runner.run_until(first, &|page| page.has_testid("approval-done")).await?;
        drop(approved);

        let mut poll = url::Url::parse(&join(base_url, "vendor/cursor/auth/poll"))
            .map_err(|e| Error::LoginFlow(format!("invalid base URL: {e}")))?;
        poll.query_pairs_mut()
            .append_pair("uuid", &uuid)
            .append_pair("verifier", &verifier);
        let (attempts, interval) = self.polls;
        for attempt in 0..attempts {
            let page = transport.navigate(poll.as_str()).await?;
            if let Ok(body) = serde_json::from_str::<Value>(&page.html) {
                if body.get("accessToken").is_some() {
                    let payload = json!({
                        "accessToken": str_field(&body, "accessToken")?,
                        "refreshToken": str_field(&body, "refreshToken")?,
                        "authId": body.get("authId").cloned().unwrap_or(Value::Null),
                    });
                    return Ok(vec![ProviderCapture::new(
                        "cursor",
                        AgentSoftware::CursorCli,
                        CredentialKind::RotatingToken,
                        None,
                        payload,
                    )]);
                }
            }
            if attempt + 1 < attempts {
                tokio::time::sleep(interval).await;
            }
        }
        Err(Error::LoginFlow(
            "the approved native login never produced tokens".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let pkce = Pkce::generate();
        assert_eq!(pkce.verifier.len(), 43, "256 bits, unpadded base64url");
        assert_eq!(
            pkce.challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(pkce.verifier.as_bytes()))
        );
        assert_ne!(pkce.state, Pkce::generate().state);
    }

    #[test]
    fn debug_output_never_carries_secrets() {
        let capture = ProviderCapture::new(
            "github",
            AgentSoftware::Copilot,
            CredentialKind::LongLivedIssuedToken,
            None,
            json!({ COPILOT_TOKEN_ENV: "github_pat_SECRET", "token_kind": "issued-token" }),
        );
        let shown = format!("{capture:?}");
        assert!(!shown.contains("github_pat_SECRET"));
        assert!(shown.contains(COPILOT_TOKEN_ENV), "keys are shown: {shown}");
        let identity = format!("{:?}", Identity::new("a@example.com", "hunter2"));
        assert!(!identity.contains("hunter2"));
        let pkce = format!("{:?}", Pkce::generate());
        assert!(pkce.contains("redacted"));
    }

    #[test]
    fn same_origin_compares_scheme_host_and_port() {
        assert!(same_origin("http://127.0.0.1:1/a", "http://127.0.0.1:1/b"));
        assert!(!same_origin("http://127.0.0.1:1/a", "http://127.0.0.1:2/a"));
        assert!(!same_origin(
            "http://127.0.0.1:1/a",
            "https://127.0.0.1:1/a"
        ));
        assert!(!same_origin("not a url", "http://127.0.0.1:1/a"));
    }

    #[test]
    fn device_bound_cookie_names_are_recognized() {
        assert!(cookie_is_device_bound("google_dbsc_bound"));
        assert!(cookie_is_device_bound("Device-Bound-Session"));
        assert!(!cookie_is_device_bound("vendor_google_sid"));
    }

    #[test]
    fn declared_kinds_agree_with_the_classifier() {
        // The storage guard refuses a disagreement; pin each adapter's payload
        // shape against the classifier here so a drift fails a unit test, not
        // only an integration one.
        let cases = [
            (
                AgentSoftware::Codex,
                CredentialKind::RotatingToken,
                json!({"tokens": {"refresh_token": "r", "access_token": "a"}}),
            ),
            (
                AgentSoftware::Grok,
                CredentialKind::RotatingToken,
                json!({"http://issuer::client": {"key": "k", "refresh_token": "r"}}),
            ),
            (
                AgentSoftware::Gemini,
                CredentialKind::LongLivedIssuedToken,
                json!({"access_token": "a", "refresh_token": "r"}),
            ),
            (
                AgentSoftware::Gemini,
                CredentialKind::BrowserSession,
                json!({"cookies": [{"name": "n"}]}),
            ),
            (
                AgentSoftware::Copilot,
                CredentialKind::LongLivedIssuedToken,
                json!({COPILOT_TOKEN_ENV: "t", "token_kind": "issued-token"}),
            ),
            (
                AgentSoftware::CursorCli,
                CredentialKind::LongLivedIssuedToken,
                json!({CURSOR_API_KEY_ENV: "k", "token_kind": "issued-token"}),
            ),
            (
                AgentSoftware::CursorCli,
                CredentialKind::RotatingToken,
                json!({"accessToken": "a", "refreshToken": "r"}),
            ),
        ];
        for (agent, kind, payload) in cases {
            assert_eq!(
                CredentialKind::classify_deep(&agent, &payload),
                kind,
                "{} payload",
                agent.cli_arg()
            );
        }
    }
}

#[cfg(test)]
mod oauth_redirect_tests {
    use super::*;

    fn client() -> OAuthClient {
        OAuthClient {
            client_id: "client".into(),
            redirect_uri: "http://127.0.0.1:1455/auth/callback".into(),
            scope: "openid".into(),
        }
    }

    fn landing(query: &str) -> PageDocument {
        PageDocument {
            final_url: format!("http://127.0.0.1:1455/auth/callback?{query}"),
            html: String::new(),
        }
    }

    #[test]
    fn redirect_with_the_wrong_state_is_discarded() {
        let pkce = Pkce::generate();
        let wrong = landing("code=abc&state=attacker-chosen");
        let error = client().authorization_code(&wrong, &pkce).unwrap_err();
        assert!(error.to_string().contains("wrong state"), "{error}");
        let right = landing(&format!("code=abc&state={}", pkce.state()));
        assert_eq!(client().authorization_code(&right, &pkce).unwrap(), "abc");
    }

    #[test]
    fn redirect_must_match_the_registered_origin_and_path_exactly() {
        let portless = OAuthClient {
            client_id: "client".into(),
            redirect_uri: "http://localhost:1455".into(),
            scope: "openid".into(),
        };
        let at = |url: &str| PageDocument {
            final_url: url.into(),
            html: String::new(),
        };
        assert!(portless.is_redirect(&at("http://localhost:1455/?code=a")));
        // A longer host that merely starts with the registered URI.
        assert!(!portless.is_redirect(&at("http://localhost:1455.attacker.test/?code=a")));
        assert!(!portless.is_redirect(&at("http://localhost:14550/?code=a")));
        assert!(!portless.is_redirect(&at("https://localhost:1455/?code=a")));
        // A different path on the registered origin.
        assert!(!client().is_redirect(&at("http://127.0.0.1:1455/auth/callbackx?code=a")));
        assert!(client().is_redirect(&at("http://127.0.0.1:1455/auth/callback?code=a")));
    }

    /// Serves a page that names a second-factor step and nothing else.
    struct ChallengePage;

    impl LoginTransport for ChallengePage {
        async fn navigate(&self, _url: &str) -> Result<PageDocument> {
            unreachable!("the runner starts from a page it was given")
        }

        async fn submit_form(&self, _url: &str, _form: &[(&str, &str)]) -> Result<PageDocument> {
            panic!("a runner that must not type answered the second factor");
        }
    }

    /// A hook that would happily supply a code, and records that it was asked.
    #[derive(Default)]
    struct EagerHook(std::sync::atomic::AtomicBool);

    impl ChallengeHook for EagerHook {
        async fn on_challenge(&self, _: &LoginChallenge) -> Result<Vec<(String, String)>> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![("code".into(), "123456".into())])
        }
    }

    #[tokio::test]
    async fn a_runner_that_must_not_type_does_not_answer_a_second_factor() {
        let contract = ProviderPageContract::standard("google");
        let identity = Identity::new("", "");
        let consent = ConsentPolicy::new("", Vec::<String>::new());
        let hook = EagerHook::default();
        let runner =
            ProviderLoginRunner::new(&contract, &identity, &consent, &ChallengePage, &hook)
                .without_credentials();
        let page = PageDocument {
            final_url: "http://127.0.0.1:1/vendor/google/login?flow=f".into(),
            html: "<h1 data-testid=\"totp-title\">Two-step verification</h1>\
                   <form method=\"post\" action=\"/vendor/google/login\"></form>"
                .into(),
        };
        let error = runner.run_until(page, &|_| false).await.unwrap_err();
        assert!(matches!(error, Error::OperatorLoginRequired(_)), "{error}");
        assert!(
            !hook.0.load(std::sync::atomic::Ordering::SeqCst),
            "the hook must not even be asked"
        );
    }

    #[test]
    fn redirect_to_another_uri_or_with_an_error_is_refused() {
        let pkce = Pkce::generate();
        let elsewhere = PageDocument {
            final_url: format!("http://127.0.0.1:9/other?code=abc&state={}", pkce.state()),
            html: String::new(),
        };
        assert!(client().authorization_code(&elsewhere, &pkce).is_err());
        let denied = landing(&format!("error=access_denied&state={}", pkce.state()));
        let error = client().authorization_code(&denied, &pkce).unwrap_err();
        assert!(error.to_string().contains("access_denied"), "{error}");
        let no_code = landing(&format!("state={}", pkce.state()));
        assert!(client().authorization_code(&no_code, &pkce).is_err());
    }

    #[test]
    fn page_helpers_read_forms_hidden_fields_and_repeated_hooks() {
        let page = PageDocument {
            final_url: "http://127.0.0.1:1/vendor/x/login?flow=f".into(),
            html: "<form method=\"post\" action=\"/vendor/x/login\">\
                   <input type=\"hidden\" name=\"flow\" value=\"a&amp;b\">\
                   <input name=\"email\" type=\"text\">\
                   <li data-testid=\"s\">one</li><li data-testid=\"s\">two</li></form>"
                .into(),
        };
        assert_eq!(
            page.form_action().as_deref(),
            Some("http://127.0.0.1:1/vendor/x/login")
        );
        assert_eq!(
            page.hidden_fields(),
            vec![("flow".to_string(), "a&b".to_string())]
        );
        assert_eq!(page.testids("s"), vec!["one", "two"]);
    }
}
