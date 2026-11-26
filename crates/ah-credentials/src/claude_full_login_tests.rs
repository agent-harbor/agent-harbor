// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the Claude full-login mint, custody and materialization.
//!
//! # Mocks, and why each is needed
//!
//! - **The provider** is the in-process hermetic mock `ah-cred-test-server`
//!   ([`ah_cred_test_server::claude_oauth`]: authorize page, token endpoint,
//!   profile, `GET /v1/code/sessions`) on loopback. A real Claude account
//!   cannot be driven to a wrong state or a refusal on demand, and a test
//!   must never present a token to Anthropic. Every identity and token is
//!   invented.
//! - **The browser** is [`HttpConsent`], a scripted stand-in that fetches the
//!   authorize page, posts its approval form and follows the redirect to the
//!   loopback listener with plain HTTP. These tests are about the listener,
//!   the exchange, the account check and custody, and need to misbehave on
//!   purpose (a forged `state`, a second callback, a request for another
//!   path), which a real browser driving a real page cannot be made to do.
//!   The real-Chromium path (the CDP driver of production) is covered by
//!   `crates/ah-cli/tests/credentials_full_login_cld_m1.rs`.
//! - **A malformed provider answer** comes from `wiremock`, because the
//!   hermetic mock always answers well-formed.
//! - **The credential store** is a real registry in a temporary directory,
//!   with an invented vault device id in `vault/this-device.json` (only its
//!   id is read).

use super::*;
use ah_cred_test_server::claude_oauth::{
    ClaudeOauthAccount, ClaudeOauthScript, DEFAULT_GRANTED_SCOPES, PREFIX,
};
use ah_cred_test_server::{AppState, ServerConfig};
use std::sync::{Arc, Mutex};

const DEVICE: &str = "fedcba9876543210fedcba9876543210";

pub(crate) fn alice() -> ClaudeOauthAccount {
    ClaudeOauthAccount {
        account_uuid: "00000000-0000-4000-8000-00000000a11c".into(),
        email: "alice@example.test".into(),
        organization_uuid: "00000000-0000-4000-8000-0000000a0a11".into(),
        organization_type: "claude_max".into(),
        rate_limit_tier: "default_claude_max_20x".into(),
    }
}

pub(crate) fn bob() -> ClaudeOauthAccount {
    ClaudeOauthAccount {
        account_uuid: "00000000-0000-4000-8000-000000000b0b".into(),
        email: "bob@example.test".into(),
        organization_uuid: "00000000-0000-4000-8000-0000000b0b0b".into(),
        organization_type: "claude_pro".into(),
        rate_limit_tier: "default_claude_pro".into(),
    }
}

pub(crate) struct Provider {
    pub(crate) state: AppState,
    pub(crate) base: String,
    _server: tokio::task::JoinHandle<()>,
}

impl Provider {
    pub(crate) async fn start(account: Option<ClaudeOauthAccount>) -> Self {
        let state = AppState::new(ServerConfig::default());
        state.set_claude_oauth_script(ClaudeOauthScript {
            signed_in: account,
            ..ClaudeOauthScript::default()
        });
        let (addr, server) =
            ah_cred_test_server::serve("127.0.0.1:0".parse().unwrap(), state.clone())
                .await
                .expect("start the mock provider");
        Self {
            state,
            base: format!("http://127.0.0.1:{}{PREFIX}", addr.port()),
            _server: server,
        }
    }

    pub(crate) fn endpoints(&self) -> FullLoginEndpoints {
        FullLoginEndpoints::with_overrides(
            Some(&format!("{}/cai/oauth/authorize", self.base)),
            Some(&format!("{}{TOKEN_PATH}", self.base)),
            Some(&format!("{}/api/oauth/profile", self.base)),
        )
        .expect("loopback endpoints are accepted")
    }

    pub(crate) fn request(&self) -> FullLoginRequest {
        let mut request = FullLoginRequest::new(self.endpoints());
        request.callback_timeout = Duration::from_secs(10);
        request
    }

    /// Sign the mock's browser in to `account` (`None`: signed out).
    pub(crate) fn sign_in(&self, account: Option<ClaudeOauthAccount>) {
        self.state.set_claude_oauth_script(ClaudeOauthScript {
            signed_in: account,
            ..ClaudeOauthScript::default()
        });
    }

    pub(crate) async fn sessions_status(&self, bearer: &str) -> u16 {
        reqwest::Client::new()
            .get(format!("{}/v1/code/sessions", self.base))
            .bearer_auth(bearer)
            .send()
            .await
            .expect("sessions request")
            .status()
            .as_u16()
    }
}

/// How [`HttpConsent`] misbehaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Behaviour {
    Honest,
    ForgeState,
    CallbackTwice,
    OtherPathFirst,
}

/// The scripted browser stand-in (see the module header).
pub(crate) struct HttpConsent {
    behaviour: Behaviour,
    second_callback_answered: Arc<Mutex<Option<bool>>>,
}

impl HttpConsent {
    pub(crate) fn new(behaviour: Behaviour) -> Self {
        Self {
            behaviour,
            second_callback_answered: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait::async_trait]
impl ConsentTransport for HttpConsent {
    async fn approve(
        &mut self,
        authorize_url: &Url,
        _redirected: watch::Receiver<bool>,
    ) -> Result<(), FullLoginError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let page = client.get(authorize_url.clone()).send().await.unwrap().text().await.unwrap();
        if page.contains("Continue with email") {
            return Err(FullLoginError::NotSignedIn("sign-in page".into()));
        }
        assert!(
            page.contains(ClaudeConsentLocators::CONSENT_HEADING_MARKER),
            "{page}"
        );
        let mut form_url = authorize_url.clone();
        form_url.set_query(None);
        let fields: Vec<(String, String)> = authorize_url.query_pairs().into_owned().collect();
        let answer = client.post(form_url).form(&fields).send().await.unwrap();
        assert_eq!(answer.status().as_u16(), 303, "the approval redirects");
        let location = answer.headers()["location"].to_str().unwrap().to_string();
        let mut callback = Url::parse(&location).unwrap();
        if self.behaviour == Behaviour::OtherPathFirst {
            let mut other = callback.clone();
            other.set_path("/favicon.ico");
            let _ = client.get(other).send().await;
        }
        if self.behaviour == Behaviour::ForgeState {
            let pairs: Vec<(String, String)> = callback
                .query_pairs()
                .into_owned()
                .map(|(k, v)| {
                    if k == "state" {
                        (k, "forged-state-value".into())
                    } else {
                        (k, v)
                    }
                })
                .collect();
            callback.query_pairs_mut().clear().extend_pairs(pairs);
        }
        let _ = client.get(callback.clone()).send().await;
        if self.behaviour == Behaviour::CallbackTwice {
            let second = client.get(callback).send().await;
            *self.second_callback_answered.lock().unwrap() = Some(second.is_ok());
        }
        Ok(())
    }
}

pub(crate) struct Store {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) config: CredentialsConfig,
}

impl Store {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            storage_path: Some(dir.path().join("credentials")),
            ..Default::default()
        };
        let vault = dir.path().join("credentials/vault");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::write(
            vault.join("this-device.json"),
            json!({ "id": DEVICE }).to_string(),
        )
        .unwrap();
        Self { _dir: dir, config }
    }

    pub(crate) async fn entry(&self, name: &str) -> Account {
        load_registry(&self.config)
            .await
            .unwrap()
            .find_account_by_name_and_agent(name, &AgentSoftware::Claude)
            .cloned()
            .expect("entry")
    }

    pub(crate) async fn stored(&self, name: &str) -> Value {
        read_account_credentials(&self.config, &self.entry(name).await, None)
            .await
            .unwrap()
    }
}

#[test]
fn endpoints_must_be_https_or_loopback_http() {
    let ok = |url: &str| FullLoginEndpoints::with_overrides(None, Some(url), None).is_ok();
    assert!(ok("https://auth.example.test/v1/oauth/token"));
    assert!(ok("http://127.0.0.1:9/v1/oauth/token"));
    assert!(ok("http://localhost:9/v1/oauth/token"));
    assert!(ok("http://[::1]:9/v1/oauth/token"));
    assert!(!ok("http://auth.example.test/v1/oauth/token"));
    assert!(!ok("http://10.0.0.5/v1/oauth/token"));
    assert!(!ok("ftp://127.0.0.1/v1/oauth/token"));
    assert!(!ok("https://user@auth.example.test/v1/oauth/token"));
    for (authorize, profile) in [
        (Some("http://claude.example.test/authorize"), None),
        (None, Some("http://api.example.test/api/oauth/profile")),
    ] {
        let error = FullLoginEndpoints::with_overrides(authorize, None, profile).unwrap_err();
        assert_eq!(error.code(), "config", "{error}");
    }
    let refresh = FullLoginEndpoints::with_overrides(None, Some("http://127.0.0.1:9/oauth"), None)
        .unwrap()
        .refresh_endpoints(None);
    assert!(matches!(refresh, Err(FullLoginError::Config(_))));
}

#[test]
fn authorize_url_has_claude_codes_parameters_in_order() {
    let pkce = Pkce::generate();
    let url =
        FullLoginEndpoints::production().authorize_url("http://localhost:4321/callback", &pkce);
    assert!(
        url.as_str()
            .starts_with("https://claude.com/cai/oauth/authorize?code=true&client_id=")
    );
    let names: Vec<String> = url.query_pairs().map(|(k, _)| k.into_owned()).collect();
    assert_eq!(
        names,
        [
            "code",
            "client_id",
            "response_type",
            "redirect_uri",
            "scope",
            "code_challenge",
            "code_challenge_method",
            "state"
        ]
    );
    let get = |name: &str| url.query_pairs().find(|(k, _)| k == name).unwrap().1.into_owned();
    assert_eq!(get("client_id"), crate::claude::CLAUDE_OAUTH_CLIENT_ID);
    assert_eq!(get("scope"), FULL_LOGIN_SCOPES);
    assert_eq!(get("redirect_uri"), "http://localhost:4321/callback");
    assert_eq!(get("code_challenge_method"), "S256");
    assert_eq!(get("state"), pkce.state());
}

#[test]
fn consent_page_classification_fails_closed() {
    const ORIGIN: &str = "https://claude.example.test";
    let ready = ConsentPageState {
        origin: ORIGIN.into(),
        complete: true,
        approve: 1,
        consent: 1,
        ..Default::default()
    };
    assert_eq!(classify_consent_page(&ready, ORIGIN), ConsentPage::Ready);
    let with = |f: &dyn Fn(&mut ConsentPageState)| {
        let mut state = ready.clone();
        f(&mut state);
        classify_consent_page(&state, ORIGIN)
    };
    assert_eq!(with(&|s| s.complete = false), ConsentPage::Wait);
    assert!(matches!(
        with(&|s| s.origin = "https://login.example.test".into()),
        ConsentPage::NotSignedIn(_)
    ));
    assert!(matches!(
        with(&|s| s.sign_in = 1),
        ConsentPage::NotSignedIn(_)
    ));
    assert_eq!(with(&|s| s.refused = 1), ConsentPage::Refused);
    assert!(matches!(
        with(&|s| s.approve = 2),
        ConsentPage::Unexpected(_)
    ));
    assert_eq!(
        with(&|s| s.consent = 0),
        ConsentPage::Wait,
        "an Authorize button alone is not enough"
    );
    assert_eq!(with(&|s| s.approve = 0), ConsentPage::Wait);
}

#[test]
fn callback_checks_path_state_and_code() {
    let ok = check_callback("GET", "/callback?code=abc&state=s1", "s1");
    assert_eq!(ok.unwrap().as_str(), "abc");
    for (method, target) in [
        ("POST", "/callback?code=abc&state=s1"),
        ("GET", "/favicon.ico"),
        ("GET", "/callback?code=abc&state=s2"),
        ("GET", "/callback?code=abc"),
        ("GET", "/callback?code=abc&state=s1&state=s1"),
        ("GET", "/callback?state=s1"),
        ("GET", "/callback?code=a&code=b&state=s1"),
    ] {
        let error = check_callback(method, target, "s1").unwrap_err();
        assert_eq!(error.code(), "unexpected-redirect", "{method} {target}");
    }
    assert_eq!(
        check_callback("GET", "/callback?error=access_denied&state=s1", "s1").unwrap_err(),
        FullLoginError::ConsentRefused
    );
}

#[test]
fn fingerprints_are_short_and_compare_by_prefix() {
    let fp = account_fingerprint(" 00000000-0000-4000-8000-00000000a11c ");
    assert_eq!(
        fp,
        account_fingerprint("00000000-0000-4000-8000-00000000a11c")
    );
    assert_eq!(fp.len(), 64);
    assert!(fingerprint_matches(&fp[..12], &fp));
    assert!(fingerprint_matches(&fp.to_ascii_uppercase(), &fp));
    assert!(
        !fingerprint_matches(&fp[..11], &fp),
        "too short to name an account"
    );
    assert!(!fingerprint_matches("zzzzzzzzzzzz", &fp));
    assert_eq!(short_fingerprint(&fp).len(), 12);
}

#[test]
fn secrets_are_redacted_in_debug() {
    let payload =
        SecretPayload::new(json!({"claudeAiOauth": {"refreshToken": "sk-ant-ort01-secret"}}));
    assert!(!format!("{payload:?}").contains("secret"));
    let minted = MintedFullLogin {
        payload,
        account_fingerprint: "ab".repeat(32),
        organization_fingerprint: None,
        subscription_type: Some("max".into()),
        scopes: vec!["user:profile".into()],
        expires_at: Utc::now(),
    };
    let shown = format!("{minted:?}");
    assert!(!shown.contains("sk-ant"), "{shown}");
    assert!(shown.contains("abababababab"), "{shown}");
}

/// The whole library path without a browser: mint, custody, materialize
/// (with and without a refresh), and a re-authentication.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mint_store_materialize_and_reauthenticate() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();

    let minted = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .expect("mint");
    assert_eq!(
        minted.account_fingerprint,
        account_fingerprint(&alice().account_uuid)
    );
    assert_eq!(minted.subscription_type.as_deref(), Some("max"));
    let oauth = &minted.payload.expose()["claudeAiOauth"];
    assert_eq!(
        oauth["scopes"],
        json!(DEFAULT_GRANTED_SCOPES.split_whitespace().collect::<Vec<_>>())
    );
    assert_eq!(oauth["rateLimitTier"], "default_claude_max_20x");
    assert!(oauth["expiresAt"].as_i64().unwrap() > Utc::now().timestamp_millis());
    assert!(oauth.get("refreshTokenExpiresAt").is_none());
    let minted_refresh = oauth["refreshToken"].as_str().unwrap().to_string();

    let (held, outcome) = store_full_login(&store.config, "work", &minted, false).await.unwrap();
    assert_eq!(outcome, StoreOutcome::NewCustody);
    assert_eq!(held.holder.as_ref().unwrap().device, DEVICE);
    assert_eq!(
        held.credential_kind,
        Some(crate::kind::CredentialKind::RotatingToken)
    );

    // Not due: materialized as stored, with the placeholder.
    let endpoints = provider.endpoints().refresh_endpoints(None).unwrap();
    let dir = store._dir.path().join("claude-config/work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(STATE_FILE),
        r#"{"theme":"dark","hasCompletedOnboarding":false}"#,
    )
    .unwrap();
    let done = materialize(
        &store.config,
        &held,
        &dir,
        DEFAULT_LAUNCH_MARGIN,
        &endpoints,
    )
    .await
    .unwrap();
    assert!(!done.refreshed);
    assert_eq!(done.env_removals(), CHILD_ENV_REMOVALS);
    let written: Value =
        serde_json::from_slice(&std::fs::read(&done.credentials_file).unwrap()).unwrap();
    assert_eq!(
        written["claudeAiOauth"]["refreshToken"],
        REFRESH_TOKEN_PLACEHOLDER
    );
    assert_eq!(
        written["claudeAiOauth"]["accessToken"],
        oauth["accessToken"]
    );
    assert_eq!(written["claudeAiOauth"]["subscriptionType"], "max");
    let text = std::fs::read_to_string(&done.credentials_file).unwrap();
    assert!(!text.contains(&minted_refresh));
    assert!(!text.contains(ACCOUNT_RECORD_KEY));
    let state: Value =
        serde_json::from_slice(&std::fs::read(dir.join(STATE_FILE)).unwrap()).unwrap();
    assert_eq!(state["hasCompletedOnboarding"], true);
    assert_eq!(
        state["theme"], "dark",
        "the state file is merged, not clobbered"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&done.credentials_file), 0o600);
        assert_eq!(mode(&dir), 0o700);
    }
    assert_eq!(
        provider.sessions_status(oauth["accessToken"].as_str().unwrap()).await,
        200
    );

    // A margin longer than the token's life: refreshed under the lock first.
    let long = Duration::from_secs(24 * 3600);
    let again = materialize(&store.config, &held, &dir, long, &endpoints).await.unwrap();
    assert!(again.refreshed);
    let stored = store.stored("work").await;
    assert_ne!(
        stored["claudeAiOauth"]["refreshToken"],
        minted_refresh.as_str(),
        "rotated"
    );
    assert!(read_journal_absent(&store.config, &held).await);
    assert_eq!(provider.state.claude_oauth_report().refreshes, 1);
    // The refreshed login is what is materialized, still with the placeholder.
    let text = std::fs::read_to_string(&again.credentials_file).unwrap();
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        written["claudeAiOauth"]["accessToken"],
        stored["claudeAiOauth"]["accessToken"]
    );
    assert_eq!(
        written["claudeAiOauth"]["refreshToken"],
        REFRESH_TOKEN_PLACEHOLDER
    );
    assert!(!text.contains(stored["claudeAiOauth"]["refreshToken"].as_str().unwrap()));

    // A margin too large to subtract from the expiry is due, not a panic.
    let huge = materialize(&store.config, &held, &dir, Duration::MAX, &endpoints)
        .await
        .unwrap();
    assert!(huge.refreshed);
    assert_eq!(provider.state.claude_oauth_report().refreshes, 2);

    // A re-authentication of the same account: replaced in place, the
    // recorded failure and a stale journal cleared, the holder kept.
    let mut registry = load_registry(&store.config).await.unwrap();
    let entry = registry.accounts.iter_mut().find(|a| a.name == "work").unwrap();
    entry.status = AccountStatus::Expired;
    entry.holder.as_mut().unwrap().last_refresh_error = crate::held::NEEDS_LOGIN.into();
    let since = entry.holder.as_ref().unwrap().since;
    save_registry(&store.config, &registry).await.unwrap();
    let journal = crate::held::journal_path(&store.config, &held).unwrap();
    std::fs::write(&journal, r#"{"state":"sent","started_at":"2026-01-01T00:00:00Z","presented_refresh_token_sha256":"00"}"#).unwrap();
    let second = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .unwrap();
    let (updated, outcome) = store_full_login(&store.config, "work", &second, false).await.unwrap();
    assert_eq!(outcome, StoreOutcome::Reauthenticated);
    assert_eq!(updated.status, AccountStatus::Active);
    let holder = updated.holder.unwrap();
    assert!(holder.last_refresh_error.is_empty());
    assert_eq!(holder.since, since, "the holder record is kept");
    assert!(!journal.exists());
    assert_eq!(
        store.stored("work").await["claudeAiOauth"]["refreshToken"],
        second.payload.expose()["claudeAiOauth"]["refreshToken"]
    );
}

async fn read_journal_absent(config: &CredentialsConfig, account: &Account) -> bool {
    crate::held::read_journal(config, account).await.unwrap().is_none()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forged_state_is_an_unexpected_redirect_and_nothing_is_exchanged() {
    let provider = Provider::start(Some(alice())).await;
    let error = mint_full_login(
        &mut HttpConsent::new(Behaviour::ForgeState),
        &provider.request(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "unexpected-redirect", "{error}");
    assert_eq!(provider.state.claude_oauth_report().code_exchanges, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_callback_is_never_accepted() {
    let provider = Provider::start(Some(alice())).await;
    let mut transport = HttpConsent::new(Behaviour::CallbackTwice);
    let answered = transport.second_callback_answered.clone();
    mint_full_login(&mut transport, &provider.request())
        .await
        .expect("the first callback mints");
    assert_eq!(
        *answered.lock().unwrap(),
        Some(false),
        "the listener is closed after the first request"
    );
    assert_eq!(provider.state.claude_oauth_report().code_exchanges, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_for_another_path_first_fails_closed() {
    let provider = Provider::start(Some(alice())).await;
    let error = mint_full_login(
        &mut HttpConsent::new(Behaviour::OtherPathFirst),
        &provider.request(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "unexpected-redirect", "{error}");
    assert_eq!(provider.state.claude_oauth_report().code_exchanges, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_profile_of_another_account_is_wrong_account() {
    let provider = Provider::start(Some(bob())).await;
    let mut request = provider.request();
    request.expected_account = Some(account_fingerprint(&alice().account_uuid)[..16].to_string());
    let error = mint_full_login(&mut HttpConsent::new(Behaviour::Honest), &request)
        .await
        .unwrap_err();
    match &error {
        FullLoginError::WrongAccount { expected, found } => {
            assert_eq!(
                expected,
                &short_fingerprint(&account_fingerprint(&alice().account_uuid))
            );
            assert_eq!(
                found,
                &short_fingerprint(&account_fingerprint(&bob().account_uuid))
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!error.to_string().contains(&bob().account_uuid));

    // The store refuses another account's login under an existing name, and
    // keeps the stored login.
    let store = Store::new();
    let alice_provider = Provider::start(Some(alice())).await;
    let alice_login = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &alice_provider.request(),
    )
    .await
    .unwrap();
    store_full_login(&store.config, "work", &alice_login, false).await.unwrap();
    let before = store.stored("work").await;
    let bob_login = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .unwrap();
    let error = store_full_login(&store.config, "work", &bob_login, false).await.unwrap_err();
    assert_eq!(error.code(), "wrong-account", "{error}");
    assert_eq!(store.stored("work").await, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inference_only_grant_is_refused() {
    let provider = Provider::start(Some(alice())).await;
    provider.state.set_claude_oauth_script(ClaudeOauthScript {
        signed_in: Some(alice()),
        granted_scopes: Some("user:inference user:profile".into()),
        ..ClaudeOauthScript::default()
    });
    let error = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        FullLoginError::InsufficientScope("user:sessions:claude_code".into())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_answers_fail_closed() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let provider = Provider::start(Some(alice())).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "sk-ant-oat01-fake-access",
            "expires_in": 3600,
            "scope": DEFAULT_GRANTED_SCOPES,
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/oauth/profile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "organization": {} })))
        .mount(&server)
        .await;
    let mut request = provider.request();
    request.endpoints.token = Url::parse(&format!("{}{TOKEN_PATH}", server.uri())).unwrap();
    let error = mint_full_login(&mut HttpConsent::new(Behaviour::Honest), &request)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        FullLoginError::MalformedAnswer("the token answer carries no refresh_token".into())
    );

    // A well-formed grant whose profile names no account.
    let mut request = provider.request();
    request.endpoints.profile = Url::parse(&format!("{}/api/oauth/profile", server.uri())).unwrap();
    let error = mint_full_login(&mut HttpConsent::new(Behaviour::Honest), &request)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        FullLoginError::MalformedAnswer("the profile answer names no account".into())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn materialize_refuses_a_login_not_held_here() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let minted = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .unwrap();
    let (held, _) = store_full_login(&store.config, "work", &minted, false).await.unwrap();
    let mut registry = load_registry(&store.config).await.unwrap();
    registry
        .accounts
        .iter_mut()
        .find(|a| a.name == "work")
        .unwrap()
        .holder
        .as_mut()
        .unwrap()
        .device = "another-device".into();
    save_registry(&store.config, &registry).await.unwrap();
    let dir = store._dir.path().join("cfg");
    let error = materialize(
        &store.config,
        &held,
        &dir,
        DEFAULT_LAUNCH_MARGIN,
        &provider.endpoints().refresh_endpoints(None).unwrap(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "not-held", "{error}");
    assert!(!dir.exists());
}
