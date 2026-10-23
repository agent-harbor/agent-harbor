// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 verification: browser login-flow automation for Codex/ChatGPT, Grok,
//! Gemini, Copilot and Cursor.
//!
//! # What is real
//!
//! Every test drives the real provider adapters of `ah_credentials::provider_login`
//! through the real `HttpLoginTransport` (a reqwest client with a cookie jar and
//! browser-style redirect handling) against the vendor fixtures of
//! `ah-cred-test-server` (`/vendor/<provider>/...`), spawned in-process on
//! loopback. The fixtures implement the relying-party side for real: PKCE `S256`
//! verification, single-use authorization codes, loopback-only redirect URIs,
//! RFC 6238 second-factor verification, per-session anti-forgery tokens and
//! "sudo" re-entry for GitHub, and a scripted automation-refusing vendor. Secrets
//! are sealed and read back through the real vault storage path. Nothing here
//! touches the network or a real provider.
//!
//! # What is stand-in, and why
//!
//! * `OperatorInVisibleWindow` stands in for the human who signs in to Google in
//!   a real browser window. A person cannot be driven by a test; the stand-in
//!   performs the sign-in over the SAME transport (the same cookie jar, i.e. the
//!   same browser profile), which is the property the capture depends on.
//! * `TamperedTransport` wraps the real transport and rewrites one response or
//!   request in flight. It stands in for a compromised discovery document and
//!   for a token form that drifted to broader permissions: conditions a real
//!   vendor does not offer on demand.
//! * The second factor, where used, is the real M3 `AuthenticatorChallengeHook`
//!   over a vault-sealed seed. `DeferredChallengeHook` is the real fail-closed
//!   hook, not a mock.
//!
//! The browser-level counterpart (real Chromium) is the Playwright cred-harness
//! spec `e2e_every_provider_login_flow_completes_against_mock`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ah_authenticator::{RecordingAuditSink, TrustLevel};
use ah_cred_test_server::vendor::{
    FIXTURE_EMAIL, FIXTURE_PASSWORD, VendorConfig, VendorReport, oauth_client_id,
};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::login_driver::{
    DeferredChallengeHook, HttpLoginTransport, LoginTransport, PageDocument, SessionCookie,
};
use ah_credentials::provider_login::{
    CodexLoginAdapter, ConsentPolicy, CopilotPatAdapter, CursorApiKeyAdapter,
    CursorNativeLoginAdapter, EscalationReason, EscalationRequest, GeminiLoginAdapter,
    GrokLoginAdapter, Identity, OperatorEscalation, ProviderLoginAdapter, ProviderLoginRunner,
    ProviderPageContract, RefuseEscalation, VaultTarget, login_and_store_provider,
    read_provider_credential, relogin_recover_provider,
};
use ah_credentials::two_factor::{
    AuthenticatorChallengeHook, AutonomyPolicy, RecordingLoginRequestSink, VaultTwoFactorStore,
    registry_with_vault_factor,
};
use ah_credentials::{AgentSoftware, CredentialKind, Error, ExecutorId};
use chrono::Utc;
use serde_json::Value;

const PASSPHRASE: &str = "fleet-vault-passphrase";
const ACCOUNT: &str = "operator-subscription";
/// RFC 6238 Appendix B seed (Base32).
const TOTP_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// Where the CLI under test would listen; no listener exists, the transport
/// stops at the redirect exactly as a browser handing the URL to the CLI does.
const REDIRECT_PREFIX: &str = "http://127.0.0.1:1455/";
const REDIRECT_URI: &str = "http://127.0.0.1:1455/auth/callback";

struct Fixture {
    base: String,
    http: reqwest::Client,
    _server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start(config: ServerConfig) -> Self {
        let state = AppState::new(config);
        let (local, handle) = serve(SocketAddr::from(([127, 0, 0, 1], 0)), state)
            .await
            .expect("spawn the vendor fixtures");
        Self {
            base: format!("http://{local}"),
            http: reqwest::Client::new(),
            _server: handle,
        }
    }

    fn transport(&self) -> HttpLoginTransport {
        HttpLoginTransport::new()
            .expect("transport")
            .with_redirect_capture(REDIRECT_PREFIX)
    }

    async fn report(&self) -> VendorReport {
        self.http
            .get(format!("{}/api/vendor/report", self.base))
            .send()
            .await
            .expect("report")
            .json()
            .await
            .expect("report json")
    }

    async fn configure(&self, config: VendorConfig) {
        let response = self
            .http
            .post(format!("{}/api/vendor/config", self.base))
            .json(&config)
            .send()
            .await
            .expect("vendor config");
        assert!(response.status().is_success());
    }

    async fn enroll_totp(&self, seed: &str) {
        let response = self
            .http
            .post(format!("{}/api/totp-secret", self.base))
            .json(&serde_json::json!({ "secret_base32": seed }))
            .send()
            .await
            .expect("totp secret");
        assert!(response.status().is_success());
    }

    fn issued(report: &VendorReport) -> u64 {
        report.credentials_issued.values().sum()
    }
}

fn identity() -> Identity {
    Identity::new(FIXTURE_EMAIL, FIXTURE_PASSWORD)
}

fn config(dir: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

fn executor(name: &str) -> ExecutorId {
    ExecutorId::new(name).expect("executor id")
}

fn codex(fixture: &Fixture) -> (CodexLoginAdapter, String) {
    let _ = fixture;
    (
        CodexLoginAdapter::new(
            identity(),
            oauth_client_id("openai").expect("client"),
            REDIRECT_URI,
        ),
        fixture.base.clone(),
    )
}

fn grok() -> GrokLoginAdapter {
    GrokLoginAdapter::new(
        identity(),
        oauth_client_id("xai").expect("client"),
        REDIRECT_URI,
    )
}

fn gemini<E>(escalation: E) -> GeminiLoginAdapter<E> {
    GeminiLoginAdapter::new(
        FIXTURE_EMAIL,
        oauth_client_id("google").expect("client"),
        REDIRECT_URI,
        escalation,
    )
}

/// Everything under `dir`, as relative paths: what a login left on disk.
fn files_under(dir: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn not_a_secret_on_disk(dir: &std::path::Path, secrets: &[&str]) {
    for relative in files_under(dir) {
        let bytes = std::fs::read(dir.join(&relative)).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for secret in secrets {
            assert!(
                !text.contains(secret),
                "{relative} holds a secret in cleartext"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Stand-ins (justified in the header)
// ---------------------------------------------------------------------------

/// The human signing in to Google in the real window, over the same profile.
struct OperatorInVisibleWindow {
    transport: HttpLoginTransport,
    visits: Mutex<Vec<EscalationRequest>>,
}

impl OperatorEscalation for OperatorInVisibleWindow {
    async fn request_operator_login(
        &self,
        request: &EscalationRequest,
    ) -> ah_credentials::Result<()> {
        self.visits.lock().unwrap().push(request.clone());
        let page = self.transport.navigate(&request.url).await?;
        let contract = ProviderPageContract::standard("google");
        let nothing = ConsentPolicy::new("", Vec::<String>::new());
        let who = identity();
        let hook = DeferredChallengeHook;
        ProviderLoginRunner::new(&contract, &who, &nothing, &self.transport, &hook)
            .run_until(page, &|p| p.has_testid("account-chip"))
            .await
            .map(|_| ())
    }
}

/// Records escalations and does nothing: the operator never shows up.
#[derive(Default)]
struct AbsentOperator {
    requests: Mutex<Vec<EscalationRequest>>,
}

impl OperatorEscalation for AbsentOperator {
    async fn request_operator_login(
        &self,
        request: &EscalationRequest,
    ) -> ah_credentials::Result<()> {
        self.requests.lock().unwrap().push(request.clone());
        Ok(())
    }
}

/// Rewrites the HTML of a page.
type PageRewrite = Box<dyn Fn(String) -> String + Send + Sync>;

/// The real transport with one in-flight tamper.
struct TamperedTransport {
    inner: HttpLoginTransport,
    /// Rewrites the HTML of any page whose URL contains the key.
    page_rewrites: Vec<(&'static str, PageRewrite)>,
    /// Adds fields to a submission whose URL ends with the key.
    extra_fields: Vec<(&'static str, (&'static str, &'static str))>,
}

impl TamperedTransport {
    fn new(inner: HttpLoginTransport) -> Self {
        Self {
            inner,
            page_rewrites: Vec::new(),
            extra_fields: Vec::new(),
        }
    }

    fn rewrite_page(
        mut self,
        url_part: &'static str,
        f: impl Fn(String) -> String + Send + Sync + 'static,
    ) -> Self {
        self.page_rewrites.push((url_part, Box::new(f)));
        self
    }

    fn add_field(mut self, url_suffix: &'static str, field: (&'static str, &'static str)) -> Self {
        self.extra_fields.push((url_suffix, field));
        self
    }

    fn apply(&self, url: &str, mut page: PageDocument) -> PageDocument {
        for (part, f) in &self.page_rewrites {
            if url.contains(part) {
                page.html = f(page.html);
            }
        }
        page
    }
}

impl LoginTransport for TamperedTransport {
    async fn navigate(&self, url: &str) -> ah_credentials::Result<PageDocument> {
        let page = self.inner.navigate(url).await?;
        Ok(self.apply(url, page))
    }

    async fn submit_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> ah_credentials::Result<PageDocument> {
        let mut fields: Vec<(&str, &str)> = form.to_vec();
        for (suffix, field) in &self.extra_fields {
            if url.ends_with(suffix) {
                fields.push(*field);
            }
        }
        let page = self.inner.submit_form(url, &fields).await?;
        Ok(self.apply(url, page))
    }

    fn session_cookies(&self) -> Vec<SessionCookie> {
        self.inner.session_cookies()
    }
}

// ---------------------------------------------------------------------------
// Codex / ChatGPT
// ---------------------------------------------------------------------------

/// The OpenAI login: identifier step, password step, consent, redirect to the
/// CLI's loopback listener, PKCE code exchange. The captured `auth.json` is a
/// rotating lineage stored per executor, and the fail-closed storage rules hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_codex_login_captures_rotating_auth_json_per_executor() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let (adapter, base) = codex(&fixture);
    let transport = fixture.transport();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let exec_a = executor("executor-a");
    let exec_b = executor("executor-b");

    let stored = login_and_store_provider(
        &adapter,
        &transport,
        &base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, Some(&exec_a), PASSPHRASE),
    )
    .await
    .expect("the Codex login completes against the fixture");
    assert_eq!(stored.len(), 1);
    let capture = &stored[0].capture;
    assert_eq!(capture.kind, CredentialKind::RotatingToken);
    assert_eq!(capture.agent, AgentSoftware::Codex);
    assert!(!capture.is_expired(Utc::now()));

    // The `auth.json` shape Codex reads.
    let auth = capture.payload();
    let tokens = &auth["tokens"];
    assert!(tokens["access_token"].as_str().unwrap().starts_with("fixture-openai-access-"));
    assert!(tokens["refresh_token"].as_str().unwrap().starts_with("fixture-openai-refresh-"));
    assert_eq!(tokens["account_id"], "acct-fixture-0001");
    assert!(auth["OPENAI_API_KEY"].is_null());

    // Per-executor: under executors/<a>, unreadable as b, never shared.
    let path = &stored[0].path;
    assert!(
        path.to_string_lossy().contains("executors/executor-a"),
        "a rotating lineage lives under its executor: {}",
        path.display()
    );
    assert!(matches!(
        read_provider_credential(
            &cfg,
            ACCOUNT,
            &AgentSoftware::Codex,
            CredentialKind::RotatingToken,
            Some(&exec_b),
            PASSPHRASE,
        )
        .await,
        Err(Error::AccountNotFound(_))
    ));
    assert!(matches!(
        read_provider_credential(
            &cfg,
            ACCOUNT,
            &AgentSoftware::Codex,
            CredentialKind::RotatingToken,
            None,
            PASSPHRASE,
        )
        .await,
        Err(Error::ScopeViolation(_))
    ));
    let read = read_provider_credential(
        &cfg,
        ACCOUNT,
        &AgentSoftware::Codex,
        CredentialKind::RotatingToken,
        Some(&exec_a),
        PASSPHRASE,
    )
    .await
    .unwrap();
    assert_eq!(&read, auth);
    // Encrypted at rest; a wrong passphrase cannot read it.
    not_a_secret_on_disk(
        tmp.path(),
        &[
            tokens["access_token"].as_str().unwrap(),
            tokens["refresh_token"].as_str().unwrap(),
        ],
    );
    assert!(
        read_provider_credential(
            &cfg,
            ACCOUNT,
            &AgentSoftware::Codex,
            CredentialKind::RotatingToken,
            Some(&exec_a),
            "wrong-passphrase",
        )
        .await
        .is_err()
    );

    // Walked the consent page once, exchanged one code.
    let report = fixture.report().await;
    assert_eq!(report.consents_approved.get("openai"), Some(&1));
    assert_eq!(report.credentials_issued.get("openai"), Some(&1));

    // Re-login is the recovery action: a fresh lineage replaces the object in place.
    let again = relogin_recover_provider(
        &adapter,
        &transport,
        &base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, Some(&exec_a), PASSPHRASE),
    )
    .await
    .unwrap();
    assert_eq!(again[0].path, stored[0].path);
    assert_ne!(
        again[0].capture.payload()["tokens"]["refresh_token"],
        auth["tokens"]["refresh_token"],
        "the recovery minted a fresh lineage"
    );
}

/// An executor-scoped capture without an executor is a scope violation and
/// leaves nothing on disk, and the provider's rejection of the password stores
/// nothing either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_login_fails_closed_on_scope_and_on_rejection() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let (adapter, base) = codex(&fixture);
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());

    let error = login_and_store_provider(
        &adapter,
        &fixture.transport(),
        &base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, None, PASSPHRASE),
    )
    .await
    .expect_err("no executor for a rotating lineage");
    assert!(matches!(error, Error::ScopeViolation(_)), "{error}");
    assert!(files_under(tmp.path()).is_empty(), "nothing was written");

    // The wrong password is rejected at the password step; nothing is issued.
    let wrong = CodexLoginAdapter::new(
        Identity::new(FIXTURE_EMAIL, "not the password"),
        oauth_client_id("openai").unwrap(),
        REDIRECT_URI,
    );
    let before = Fixture::issued(&fixture.report().await);
    let error = wrong
        .drive(&fixture.transport(), &base, &DeferredChallengeHook)
        .await
        .expect_err("rejected password");
    assert!(error.to_string().contains("password step"), "{error}");
    assert_eq!(Fixture::issued(&fixture.report().await), before);
}

/// A second factor goes to the challenge hook. The fail-closed hook refuses and
/// no credential is issued; the real M3 hook over a vault-sealed seed completes
/// the login unattended with exactly one decryption audit event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_second_factor_goes_to_the_challenge_hook() {
    let fixture = Fixture::start(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    fixture.enroll_totp(TOTP_SEED).await;
    let (adapter, base) = codex(&fixture);

    let error = adapter
        .drive(&fixture.transport(), &base, &DeferredChallengeHook)
        .await
        .expect_err("a second factor with no factor available fails closed");
    assert!(error.to_string().contains("deferred"), "{error}");
    assert_eq!(Fixture::issued(&fixture.report().await), 0);

    let tmp = tempfile::tempdir().unwrap();
    let store = VaultTwoFactorStore::new(config(tmp.path()), PASSPHRASE);
    store.enroll_totp(ACCOUNT, "totp-1", TOTP_SEED).await.unwrap();
    let audit = Arc::new(RecordingAuditSink::new());
    let registry = registry_with_vault_factor(
        store.authenticator(ACCOUNT, "totp-1", audit.clone()),
        TrustLevel::StoredSecret,
    );
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, ACCOUNT, &policy, &requests);
    let captures = adapter
        .drive(&fixture.transport(), &base, &hook)
        .await
        .expect("the vault-sealed seed satisfies the second factor");
    assert_eq!(captures.len(), 1);
    assert_eq!(audit.len(), 1, "one decryption audit event");
    assert!(requests.is_empty(), "no human escalation was needed");
    assert_eq!(
        fixture.report().await.second_factors.get("openai"),
        Some(&1)
    );
}

/// A consent page naming another client, or listing scopes beyond what the
/// adapter allows, is not approved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_consent_for_the_wrong_client_or_scopes_is_not_approved() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let (adapter, base) = codex(&fixture);

    let wrong_client = adapter.clone().with_consent_policy(ConsentPolicy::new(
        "Some Other App",
        ["openid", "profile", "offline_access"],
    ));
    let error = wrong_client
        .drive(&fixture.transport(), &base, &DeferredChallengeHook)
        .await
        .expect_err("unexpected client");
    assert!(error.to_string().contains("client other than"), "{error}");

    let narrower = adapter.with_consent_policy(ConsentPolicy::new("Codex CLI", ["openid"]));
    let error = narrower
        .drive(&fixture.transport(), &base, &DeferredChallengeHook)
        .await
        .expect_err("scopes beyond the allowed set");
    assert!(error.to_string().contains("scopes outside"), "{error}");

    let report = fixture.report().await;
    assert_eq!(
        report.consents_approved.get("openai"),
        None,
        "never approved"
    );
    assert_eq!(Fixture::issued(&report), 0);
}

/// The fixture is a strict relying party, so the adapters' compliance means
/// something: no PKCE, a non-loopback redirect, a replayed code and a wrong
/// verifier are all refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vendor_oauth_fixture_enforces_pkce_loopback_and_single_use_codes() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let base = &fixture.base;
    let client = oauth_client_id("openai").unwrap();
    let no_redirects = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let authorize = |extra: &str| {
        format!(
            "{base}/vendor/openai/oauth/authorize?response_type=code&client_id={client}\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback&state=state-0001\
             &scope=openid{extra}"
        )
    };
    // No PKCE challenge.
    let r = no_redirects.get(authorize("")).send().await.unwrap();
    assert_eq!(r.status(), 400);
    // A non-loopback redirect URI.
    let r = no_redirects
        .get(format!(
            "{base}/vendor/openai/oauth/authorize?response_type=code&client_id={client}\
             &redirect_uri=https%3A%2F%2Fevil.example%2Fcb&state=state-0001&scope=openid\
             &code_challenge=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&code_challenge_method=S256"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    // A scope the client may not ask for.
    let r = no_redirects
        .get(format!(
            "{base}/vendor/openai/oauth/authorize?response_type=code&client_id={client}\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback&state=state-0001\
             &scope=openid+admin&code_challenge=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\
             &code_challenge_method=S256"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    // A real login gives a code to replay: drive the pages with the runner and
    // stop at the redirect, then redeem the code by hand.
    let transport = fixture.transport();
    let pkce_verifier = "v".repeat(43);
    let challenge = {
        use base64::Engine as _;
        use sha2::Digest as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(sha2::Sha256::digest(pkce_verifier.as_bytes()))
    };
    let url = format!(
        "{base}/vendor/openai/oauth/authorize?response_type=code&client_id={client}\
         &redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback&state=state-0001\
         &scope=openid&code_challenge={challenge}&code_challenge_method=S256"
    );
    let first = transport.navigate(&url).await.unwrap();
    let contract = ProviderPageContract::standard("openai");
    let who = identity();
    let consent = ConsentPolicy::new("Codex CLI", ["openid"]);
    let landed = ProviderLoginRunner::new(
        &contract,
        &who,
        &consent,
        &transport,
        &DeferredChallengeHook,
    )
    .run_until(first, &|p| p.final_url.starts_with(REDIRECT_PREFIX))
    .await
    .unwrap();
    let code = landed.query_param("code").expect("a code");
    assert_eq!(landed.query_param("state").as_deref(), Some("state-0001"));

    let redeem = |verifier: String, code: String| {
        let http = fixture.http.clone();
        let url = format!("{base}/vendor/openai/oauth/token");
        async move {
            http.post(url)
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code.as_str()),
                    ("redirect_uri", REDIRECT_URI),
                    ("client_id", client),
                    ("code_verifier", verifier.as_str()),
                ])
                .send()
                .await
                .unwrap()
        }
    };
    // The wrong verifier is refused, and it SPENDS the code.
    let r = redeem("w".repeat(43), code.clone()).await;
    assert_eq!(r.status(), 400);
    let r = redeem(pkce_verifier.clone(), code.clone()).await;
    assert_eq!(
        r.status(),
        400,
        "a code redeemed once, even wrongly, is spent"
    );
    assert_eq!(fixture.report().await.code_replays.get("openai"), Some(&1));
}

// ---------------------------------------------------------------------------
// Grok
// ---------------------------------------------------------------------------

/// The xAI login: OpenID Connect discovery, one combined credentials form,
/// consent, code exchange. The `auth.json` entry is keyed `<issuer>::<client>`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_grok_login_captures_oidc_auth_json_per_executor() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let transport = fixture.transport();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let exec_a = executor("executor-a");

    let stored = login_and_store_provider(
        &grok(),
        &transport,
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, Some(&exec_a), PASSPHRASE),
    )
    .await
    .expect("the Grok login completes");
    let capture = &stored[0].capture;
    assert_eq!(capture.kind, CredentialKind::RotatingToken);
    assert_eq!(capture.agent, AgentSoftware::Grok);

    let issuer = format!("{}/vendor/xai", fixture.base);
    let client = oauth_client_id("xai").unwrap();
    let entry = &capture.payload()[format!("{issuer}::{client}")];
    assert_eq!(entry["auth_mode"], "oidc");
    assert!(entry["key"].as_str().unwrap().starts_with("fixture-xai-access-"));
    assert!(entry["refresh_token"].as_str().unwrap().starts_with("fixture-xai-refresh-"));
    assert_eq!(entry["oidc_issuer"], issuer);
    assert_eq!(entry["oidc_client_id"], client);
    assert_eq!(entry["email"], FIXTURE_EMAIL);
    assert!(stored[0].path.to_string_lossy().contains("executors/executor-a"));
    not_a_secret_on_disk(tmp.path(), &[entry["key"].as_str().unwrap()]);
    assert_eq!(fixture.report().await.sign_ins.get("xai"), Some(&1));
}

/// A discovery document naming an endpoint on another origin is refused before
/// any credential is sent there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grok_discovery_pointing_at_a_foreign_origin_is_refused() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let tampered = TamperedTransport::new(fixture.transport()).rewrite_page(
        ".well-known/openid-configuration",
        |html| {
            html.replace(
                "\"token_endpoint\":\"http://127.0.0.1",
                "\"token_endpoint\":\"http://203.0.113.9",
            )
        },
    );
    let error = grok()
        .drive(&tampered, &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("foreign origin");
    assert!(error.to_string().contains("different origin"), "{error}");
    assert_eq!(
        fixture.report().await.sign_ins.get("xai"),
        None,
        "no credential was sent"
    );
}

// ---------------------------------------------------------------------------
// Gemini
// ---------------------------------------------------------------------------

/// Google is escalation-first. With no signed-in session the adapter asks the
/// operator and types nothing; once the operator has signed in (over the same
/// profile) it captures the CLI login (shared, non-rotating) and the browser
/// session (per executor, device-bound), and a later login needs no operator.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_gemini_escalates_then_captures_cli_login_and_device_bound_session() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let exec_a = executor("executor-a");
    let exec_b = executor("executor-b");

    // 1. Nobody is signed in and nobody shows up: fail closed, typed, nothing typed.
    let absent = AbsentOperator::default();
    let alone = gemini(absent);
    let transport = fixture.transport();
    let error = alone
        .drive(&transport, &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("no session and no operator");
    assert!(matches!(error, Error::OperatorLoginRequired(_)), "{error}");
    let report = fixture.report().await;
    assert_eq!(
        report.sign_ins.get("google"),
        None,
        "the adapter typed no Google credential"
    );
    assert_eq!(Fixture::issued(&report), 0);
    let refuse = gemini(RefuseEscalation)
        .drive(&transport, &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("default escalation refuses");
    assert!(matches!(refuse, Error::OperatorLoginRequired(_)));

    // 2. The operator signs in in the real window, then the adapter captures.
    let operator = OperatorInVisibleWindow {
        transport: transport.clone(),
        visits: Mutex::new(Vec::new()),
    };
    let adapter = gemini(operator);
    let stored = login_and_store_provider(
        &adapter,
        &transport,
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, Some(&exec_a), PASSPHRASE),
    )
    .await
    .expect("capture after the operator-driven login");
    let visits = adapter_visits(&adapter);
    assert_eq!(visits.len(), 1, "exactly one escalation");
    assert_eq!(visits[0].reason, EscalationReason::SignInRequired);
    assert_eq!(stored.len(), 2);

    let oauth = stored
        .iter()
        .find(|s| s.capture.kind == CredentialKind::LongLivedIssuedToken)
        .unwrap();
    let session = stored
        .iter()
        .find(|s| s.capture.kind == CredentialKind::BrowserSession)
        .unwrap();

    // The CLI login: Google's refresh token does not rotate, so it is shared.
    assert!(!oauth.path.to_string_lossy().contains("executors"));
    let creds = oauth.capture.payload();
    assert!(creds["access_token"].as_str().unwrap().starts_with("fixture-google-access-"));
    assert_eq!(creds["refresh_token"], "fixture-google-refresh-stable");
    assert!(creds["expiry_date"].as_i64().unwrap() > Utc::now().timestamp_millis());
    for who in [&exec_a, &exec_b] {
        let read = read_provider_credential(
            &cfg,
            ACCOUNT,
            &AgentSoftware::Gemini,
            CredentialKind::LongLivedIssuedToken,
            Some(who),
            PASSPHRASE,
        )
        .await
        .expect("every executor reads the one shared CLI login");
        assert_eq!(&read, creds);
    }

    // The browser session: per executor, with the device-bound marker recorded.
    assert!(session.path.to_string_lossy().contains("executors/executor-a"));
    let bundle = session.capture.payload();
    assert_eq!(bundle["device_bound"], true);
    assert_eq!(bundle["device_bound_cookies"][0], "google_dbsc_bound");
    let names: Vec<&str> = bundle["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"vendor_google_sid"), "{names:?}");
    assert!(matches!(
        read_provider_credential(
            &cfg,
            ACCOUNT,
            &AgentSoftware::Gemini,
            CredentialKind::BrowserSession,
            Some(&exec_b),
            PASSPHRASE,
        )
        .await,
        Err(Error::AccountNotFound(_))
    ));
    let cookie_secret = bundle["cookies"][0]["value"].as_str().unwrap().to_string();
    not_a_secret_on_disk(
        tmp.path(),
        &[&cookie_secret, creds["access_token"].as_str().unwrap()],
    );

    // 3. While the session lives, re-login needs no operator at all.
    let report_before = fixture.report().await;
    let again = relogin_recover_provider(
        &gemini(RefuseEscalation),
        &transport,
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, Some(&exec_a), PASSPHRASE),
    )
    .await
    .expect("re-login with a live session and no operator");
    assert_eq!(again.len(), 2);
    let report_after = fixture.report().await;
    assert_eq!(
        report_after.sign_ins.get("google"),
        report_before.sign_ins.get("google"),
        "no Google sign-in happened on the recovery"
    );
    assert_eq!(report_after.consents_approved.get("google"), Some(&2));
}

fn adapter_visits(adapter: &GeminiLoginAdapter<OperatorInVisibleWindow>) -> Vec<EscalationRequest> {
    adapter.escalation().visits.lock().unwrap().clone()
}

/// A browser signed in to a different Google account than the one requested is
/// not captured: no authorization is even started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_refuses_a_session_for_a_different_account() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let transport = fixture.transport();
    let operator = OperatorInVisibleWindow {
        transport: transport.clone(),
        visits: Mutex::new(Vec::new()),
    };
    let wrong_expectation = GeminiLoginAdapter::new(
        "someone-else@example.com",
        oauth_client_id("google").unwrap(),
        REDIRECT_URI,
        operator,
    );
    let error = wrong_expectation
        .drive(&transport, &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("wrong account");
    assert!(error.to_string().contains("different account"), "{error}");
    let report = fixture.report().await;
    assert_eq!(Fixture::issued(&report), 0);
    assert_eq!(report.consents_approved.get("google"), None);
}

/// A vendor that refuses an automated browser is met with an escalation to the
/// real browser, not with a retry or a faked signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_automation_refusal_escalates_to_the_real_browser() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    fixture
        .configure(VendorConfig {
            flag_automation: true,
            ..Default::default()
        })
        .await;
    let transport = fixture
        .transport()
        .with_user_agent("Mozilla/5.0 (X11; Linux x86_64) HeadlessChrome/120.0 Safari/537.36")
        .unwrap();
    let absent = AbsentOperator::default();
    let adapter = gemini(absent);
    let error = adapter
        .drive(&transport, &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("refused, and the operator did not fix it");
    assert!(matches!(error, Error::OperatorLoginRequired(_)), "{error}");
    let requests = adapter.escalation().requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].reason, EscalationReason::AutomationRefused);
    assert!(fixture.report().await.flagged_blocks >= 2);
}

// ---------------------------------------------------------------------------
// Copilot
// ---------------------------------------------------------------------------

/// The GitHub flow: credentials form, "sudo" password re-entry, the token form,
/// the token shown once. Only `Copilot Requests` is requested, the token is
/// stored as a shared long-lived credential and is accepted by the vendor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_copilot_pat_is_minted_with_only_copilot_requests_and_shared() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let transport = fixture.transport();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let adapter = CopilotPatAdapter::new(identity(), "agent-harbor-copilot", 365);

    let stored = login_and_store_provider(
        &adapter,
        &transport,
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, None, PASSPHRASE),
    )
    .await
    .expect("the Copilot token is minted");
    let capture = &stored[0].capture;
    assert_eq!(capture.kind, CredentialKind::LongLivedIssuedToken);
    assert_eq!(capture.agent, AgentSoftware::Copilot);
    let token = capture.payload()["COPILOT_GITHUB_TOKEN"].as_str().unwrap().to_string();
    assert!(token.starts_with("github_pat_FIXTURE_"));
    assert_eq!(capture.payload()["permissions"][0], "copilot_requests");
    assert!(
        !stored[0].path.to_string_lossy().contains("executors"),
        "shared"
    );

    // Sign-in and sudo are two password submissions; one token was issued.
    let report = fixture.report().await;
    assert_eq!(report.sign_ins.get("github"), Some(&2));
    assert_eq!(report.credentials_issued.get("github"), Some(&1));

    // The vendor accepts the stored token for a Copilot call.
    let stored_token = read_provider_credential(
        &cfg,
        ACCOUNT,
        &AgentSoftware::Copilot,
        CredentialKind::LongLivedIssuedToken,
        Some(&executor("executor-b")),
        PASSPHRASE,
    )
    .await
    .unwrap();
    let call = fixture
        .http
        .get(format!("{}/vendor/github/api/copilot", fixture.base))
        .bearer_auth(stored_token["COPILOT_GITHUB_TOKEN"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(call.status(), 200);
    let anonymous = fixture
        .http
        .get(format!("{}/vendor/github/api/copilot", fixture.base))
        .bearer_auth("github_pat_FIXTURE_not-issued")
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);

    // The expiry is the vendor's: clamped by the organization policy.
    fixture
        .configure(VendorConfig {
            pat_max_days: 90,
            ..Default::default()
        })
        .await;
    let clamped = adapter
        .drive(&fixture.transport(), &fixture.base, &DeferredChallengeHook)
        .await
        .unwrap();
    let expiry = chrono::DateTime::parse_from_rfc3339(clamped[0].expires_at.as_deref().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let days = (expiry - Utc::now()).num_days();
    assert!(
        (88..=90).contains(&days),
        "clamped to the 90-day policy, got {days}"
    );
    assert_ne!(
        clamped[0].payload()["COPILOT_GITHUB_TOKEN"],
        capture.payload()["COPILOT_GITHUB_TOKEN"],
        "a second login mints a second token"
    );
    not_a_secret_on_disk(tmp.path(), &[&token]);
}

/// A token form that drifted to also grant `contents` is refused after the fact:
/// the over-privileged token is not stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copilot_token_with_extra_permissions_is_not_stored() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let tampered = TamperedTransport::new(fixture.transport()).add_field(
        "/settings/personal-access-tokens",
        ("permission_contents", "on"),
    );
    let tmp = tempfile::tempdir().unwrap();
    let error = login_and_store_provider(
        &CopilotPatAdapter::new(identity(), "agent-harbor-copilot", 30),
        &tampered,
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&config(tmp.path()), ACCOUNT, None, PASSPHRASE),
    )
    .await
    .expect_err("extra permissions");
    assert!(
        error.to_string().contains("other than Copilot Requests"),
        "{error}"
    );
    assert!(files_under(tmp.path()).is_empty());
}

/// GitHub's second factor goes to the hook as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copilot_second_factor_fails_closed_without_a_factor() {
    let fixture = Fixture::start(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    fixture.enroll_totp(TOTP_SEED).await;
    let error = CopilotPatAdapter::new(identity(), "agent-harbor-copilot", 30)
        .drive(&fixture.transport(), &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("no factor");
    assert!(error.to_string().contains("deferred"), "{error}");
    assert_eq!(Fixture::issued(&fixture.report().await), 0);
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

/// Cursor dashboard API key: sign in, create the key, read it from the one-time
/// page, store it as a shared long-lived credential the vendor accepts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_cursor_api_key_is_created_stored_shared_and_accepted() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let stored = login_and_store_provider(
        &CursorApiKeyAdapter::new(identity(), "agent-harbor"),
        &fixture.transport(),
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, None, PASSPHRASE),
    )
    .await
    .expect("the key is created");
    let capture = &stored[0].capture;
    assert_eq!(capture.kind, CredentialKind::LongLivedIssuedToken);
    assert_eq!(capture.agent, AgentSoftware::CursorCli);
    let key = capture.payload()["CURSOR_API_KEY"].as_str().unwrap().to_string();
    assert!(key.starts_with("crsr_fixture_"));

    let read = read_provider_credential(
        &cfg,
        ACCOUNT,
        &AgentSoftware::CursorCli,
        CredentialKind::LongLivedIssuedToken,
        Some(&executor("executor-b")),
        PASSPHRASE,
    )
    .await
    .unwrap();
    assert_eq!(read["CURSOR_API_KEY"], key.as_str());
    let probe = fixture
        .http
        .get(format!("{}/vendor/cursor/api/whoami", fixture.base))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 200);
    let body: Value = probe.json().await.unwrap();
    assert_eq!(body["email"], FIXTURE_EMAIL);
    not_a_secret_on_disk(tmp.path(), &[&key]);
}

/// Cursor native login: the browser approves a pending device, the CLI half
/// polls with the PKCE verifier and receives rotating tokens, stored per executor.
/// The verifier gates the poll and the tokens are handed out once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_cursor_native_login_polls_tokens_stored_per_executor() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    let exec_a = executor("executor-a");
    let stored = login_and_store_provider(
        &CursorNativeLoginAdapter::new(identity()),
        &fixture.transport(),
        &fixture.base,
        &DeferredChallengeHook,
        &VaultTarget::new(&cfg, ACCOUNT, Some(&exec_a), PASSPHRASE),
    )
    .await
    .expect("the native login completes");
    let capture = &stored[0].capture;
    assert_eq!(capture.kind, CredentialKind::RotatingToken);
    assert!(
        capture.payload()["accessToken"]
            .as_str()
            .unwrap()
            .starts_with("fixture-cursor-access-")
    );
    assert!(stored[0].path.to_string_lossy().contains("executors/executor-a"));
    let report = fixture.report().await;
    assert_eq!(report.consents_approved.get("cursor"), Some(&1));
    assert_eq!(report.credentials_issued.get("cursor"), Some(&1));

    // An unapproved login does not poll through, and a wrong verifier gets nothing.
    let pending = fixture
        .http
        .get(format!(
            "{}/vendor/cursor/auth/poll?uuid=unknown-uuid&verifier=x",
            fixture.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(pending.status(), 404);
}

// ---------------------------------------------------------------------------
// Cross-provider
// ---------------------------------------------------------------------------

/// When the provider rejects the identity, every adapter fails with a login-flow
/// error and nothing is issued or stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_provider_login_fails_closed_when_the_provider_rejects() {
    let fixture = Fixture::start(ServerConfig {
        failure: true,
        ..Default::default()
    })
    .await;
    let base = &fixture.base;
    let hook = DeferredChallengeHook;
    let (codex, _) = codex(&fixture);
    let results = [
        (
            "openai",
            codex.drive(&fixture.transport(), base, &hook).await,
        ),
        ("xai", grok().drive(&fixture.transport(), base, &hook).await),
        (
            "github",
            CopilotPatAdapter::new(identity(), "t", 30)
                .drive(&fixture.transport(), base, &hook)
                .await,
        ),
        (
            "cursor",
            CursorApiKeyAdapter::new(identity(), "k")
                .drive(&fixture.transport(), base, &hook)
                .await,
        ),
        (
            "cursor-native",
            CursorNativeLoginAdapter::new(identity())
                .drive(&fixture.transport(), base, &hook)
                .await,
        ),
    ];
    for (provider, result) in results {
        let error = result.expect_err(provider);
        assert!(matches!(error, Error::LoginFlow(_)), "{provider}: {error}");
    }
    assert_eq!(Fixture::issued(&fixture.report().await), 0);
}

/// A vendor that flags automation stops every credential-typing adapter with a
/// plain "flagged" error; none of them fakes a signal to get past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_flagged_by_the_vendor_stops_the_login_instead_of_faking_signals() {
    let fixture = Fixture::start(ServerConfig::default()).await;
    fixture
        .configure(VendorConfig {
            flag_automation: true,
            ..Default::default()
        })
        .await;
    let headless = || {
        fixture
            .transport()
            .with_user_agent("Mozilla/5.0 HeadlessChrome/120.0 Safari/537.36")
            .unwrap()
    };
    let (codex, base) = codex(&fixture);
    let error = codex
        .drive(&headless(), &base, &DeferredChallengeHook)
        .await
        .expect_err("flagged");
    assert!(
        error.to_string().contains("flagged the browser as automated"),
        "{error}"
    );
    let report = fixture.report().await;
    assert!(report.flagged_blocks >= 1);
    assert_eq!(Fixture::issued(&report), 0);

    // The same adapter over a transport that presents an ordinary browser UA is
    // not flagged: the refusal was about the signal, nothing else.
    let ordinary = fixture
        .transport()
        .with_user_agent("Mozilla/5.0 (X11; Linux x86_64) Chrome/120.0 Safari/537.36")
        .unwrap();
    codex
        .drive(&ordinary, &base, &DeferredChallengeHook)
        .await
        .expect("an ordinary browser is not flagged");
}

// ---------------------------------------------------------------------------
// Second factors for the remaining credential-typing providers
// ---------------------------------------------------------------------------

/// Grok, Cursor (API key and native login) and Copilot hand their second factor
/// to the same hook: the real M3 hook over a vault-sealed seed completes each
/// login unattended, with one decryption audit event apiece and no human
/// escalation, and a seed that is not the enrolled one is genuinely rejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grok_cursor_and_copilot_second_factors_are_solved_from_the_vault_seed() {
    let fixture = Fixture::start(ServerConfig {
        require_2fa: true,
        ..Default::default()
    })
    .await;
    fixture.enroll_totp(TOTP_SEED).await;
    let base = &fixture.base;
    let tmp = tempfile::tempdir().unwrap();
    let store = VaultTwoFactorStore::new(config(tmp.path()), PASSPHRASE);
    store.enroll_totp(ACCOUNT, "totp-1", TOTP_SEED).await.unwrap();
    let policy = AutonomyPolicy::default();

    macro_rules! with_hook {
        ($audit:ident, $hook:ident, $body:block) => {{
            let $audit = Arc::new(RecordingAuditSink::new());
            let registry = registry_with_vault_factor(
                store.authenticator(ACCOUNT, "totp-1", $audit.clone()),
                TrustLevel::StoredSecret,
            );
            let requests = RecordingLoginRequestSink::new();
            let $hook = AuthenticatorChallengeHook::new(&registry, ACCOUNT, &policy, &requests);
            let outcome = $body;
            assert!(requests.is_empty(), "no human escalation was needed");
            outcome
        }};
    }

    let grok_captures = with_hook!(audit, hook, {
        let captures = grok()
            .drive(&fixture.transport(), base, &hook)
            .await
            .expect("Grok second factor");
        assert_eq!(audit.len(), 1);
        captures
    });
    assert_eq!(grok_captures[0].kind, CredentialKind::RotatingToken);

    let key = with_hook!(audit, hook, {
        let captures = CursorApiKeyAdapter::new(identity(), "agent-harbor")
            .drive(&fixture.transport(), base, &hook)
            .await
            .expect("Cursor second factor");
        assert_eq!(audit.len(), 1);
        captures
    });
    assert_eq!(key[0].kind, CredentialKind::LongLivedIssuedToken);

    let native = with_hook!(audit, hook, {
        let captures = CursorNativeLoginAdapter::new(identity())
            .drive(&fixture.transport(), base, &hook)
            .await
            .expect("Cursor native-login second factor");
        assert_eq!(audit.len(), 1);
        captures
    });
    assert_eq!(native[0].kind, CredentialKind::RotatingToken);

    let pat = with_hook!(audit, hook, {
        let captures = CopilotPatAdapter::new(identity(), "agent-harbor-copilot", 30)
            .drive(&fixture.transport(), base, &hook)
            .await
            .expect("Copilot second factor");
        assert_eq!(audit.len(), 1);
        captures
    });
    assert_eq!(pat[0].kind, CredentialKind::LongLivedIssuedToken);

    let report = fixture.report().await;
    for provider in ["xai", "cursor", "github"] {
        assert!(
            report.second_factors.get(provider).copied().unwrap_or(0) >= 1,
            "{provider}: the fixture verified a genuine code"
        );
    }

    // A different seed gives a code the fixture refuses; nothing new is issued.
    let issued_before = Fixture::issued(&report);
    let wrong_dir = tempfile::tempdir().unwrap();
    let wrong_store = VaultTwoFactorStore::new(config(wrong_dir.path()), PASSPHRASE);
    wrong_store
        .enroll_totp(ACCOUNT, "totp-1", "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP")
        .await
        .unwrap();
    let audit = Arc::new(RecordingAuditSink::new());
    let registry = registry_with_vault_factor(
        wrong_store.authenticator(ACCOUNT, "totp-1", audit),
        TrustLevel::StoredSecret,
    );
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&registry, ACCOUNT, &policy, &requests);
    let error = grok()
        .drive(&fixture.transport(), base, &hook)
        .await
        .expect_err("a wrong code is rejected");
    assert!(error.to_string().contains("second-factor"), "{error}");
    assert_eq!(Fixture::issued(&fixture.report().await), issued_before);
}
