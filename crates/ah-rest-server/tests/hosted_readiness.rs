// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hosted-mode local readiness contract tests.

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, config::PlatformConfig,
    mock_dependencies::MockServerDependencies,
};
use reqwest::{Client, StatusCode, header, redirect::Policy};
use serde_json::{Value, json};
use std::{
    fs::{File, metadata},
    io::Write,
    net::TcpListener,
    path::PathBuf,
    time::Duration,
};
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

const TEST_JWT_SECRET: &str = "hosted-readiness-test-secret";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-server-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let bytes = metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(
                stderr,
                "test log available at {} ({} bytes)",
                self.path.display(),
                bytes
            );
        }
    }
}

async fn spawn_hosted_server() -> (String, JoinHandle<()>) {
    spawn_hosted_server_with_fixtures(true).await
}

async fn spawn_hosted_server_with_fixtures(
    local_identity_fixtures_enabled: bool,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled,
            billing_service_url: None,
        },
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let base_url = format!("http://{}", addr);
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    wait_for_health(&base_url).await;
    (base_url, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("hosted test server did not become healthy at {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[derive(Debug)]
struct BrowserSession {
    cookie_header: String,
    csrf_token: String,
    body: Value,
}

async fn signup_and_signin(client: &Client, base_url: &str, log: &mut TestLog) -> BrowserSession {
    let email = format!("m4-{}@agent-harbor.local", Uuid::new_v4());
    let password = "CorrectHorseBatteryStaple1!";
    let signup = client
        .post(format!("{base_url}/api/v1/auth/signup"))
        .json(&json!({
            "email": email,
            "password": password,
            "name": "M4 Readiness",
        }))
        .send()
        .await
        .expect("signup request");
    log.record(format!("signup status: {}", signup.status()));
    assert_eq!(signup.status(), StatusCode::CREATED);

    let signin = client
        .post(format!("{base_url}/api/v1/auth/signin"))
        .json(&json!({ "email": email, "password": password }))
        .send()
        .await
        .expect("signin request");
    let signin_status = signin.status();
    let signin_headers = signin.headers().clone();
    let signin_body: Value = signin.json().await.expect("signin json");
    log.record(format!(
        "signin status: {signin_status}, body: {signin_body}"
    ));
    assert_eq!(signin_status, StatusCode::OK);
    assert!(
        signin_body.get("accessToken").is_none(),
        "browser signin must not return bearer tokens"
    );
    let session_cookie = response_cookie(&signin_headers, "ah_hosted_session");
    assert!(session_cookie.contains("HttpOnly"));
    assert!(session_cookie.contains("Secure"));
    assert!(session_cookie.contains("SameSite=Strict"));
    let csrf_cookie = response_cookie(&signin_headers, "ah_csrf");
    assert!(csrf_cookie.contains("Secure"));
    assert!(csrf_cookie.contains("SameSite=Strict"));
    BrowserSession {
        cookie_header: format!(
            "{}; {}",
            cookie_pair(&session_cookie),
            cookie_pair(&csrf_cookie)
        ),
        csrf_token: signin_body["csrfToken"].as_str().expect("signin csrfToken").to_string(),
        body: signin_body,
    }
}

fn response_cookie(headers: &header::HeaderMap, name: &str) -> String {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .unwrap_or_else(|| panic!("{name} Set-Cookie header"))
        .to_string()
}

fn cookie_pair(set_cookie: &str) -> String {
    set_cookie.split(';').next().expect("cookie pair").to_string()
}

#[tokio::test]
async fn hosted_public_and_tenant_scoped_contract() {
    let mut log = TestLog::new("hosted-public-and-tenant-scoped-contract");
    let (base_url, handle) = spawn_hosted_server().await;
    let client = Client::new();

    let capabilities = client
        .get(format!("{base_url}/api/v1/platform/capabilities"))
        .send()
        .await
        .expect("capabilities request");
    let capabilities_status = capabilities.status();
    let capabilities_body: Value = capabilities.json().await.expect("capabilities json");
    log.record(format!(
        "capabilities status: {capabilities_status}, body: {capabilities_body}"
    ));
    assert_eq!(capabilities_status, StatusCode::OK);
    assert_eq!(capabilities_body["mode"], "hosted");
    assert_eq!(capabilities_body["auth"], true);

    let unauth_orgs = client
        .get(format!("{base_url}/api/v1/orgs"))
        .send()
        .await
        .expect("unauth orgs request");
    let unauth_status = unauth_orgs.status();
    let unauth_body: Value = unauth_orgs.json().await.expect("unauth json");
    log.record(format!(
        "unauth orgs status: {unauth_status}, body: {unauth_body}"
    ));
    assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth_body["error"], "unauthorized");

    let session = signup_and_signin(&client, &base_url, &mut log).await;
    assert!(session.body["user"]["id"].as_str().is_some());
    assert!(session.body["tenantId"].as_str().is_some());

    let org = client
        .post(format!("{base_url}/api/v1/orgs"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "name": "M4 Readiness", "slug": format!("m4-{}", Uuid::new_v4()) }))
        .send()
        .await
        .expect("create org");
    let org_status = org.status();
    let org_body: Value = org.json().await.expect("org json");
    log.record(format!("create org status: {org_status}, body: {org_body}"));
    assert_eq!(org_status, StatusCode::CREATED);
    let org_id = org_body["id"].as_str().expect("org id");

    let missing_csrf = client
        .post(format!("{base_url}/api/v1/orgs"))
        .header(header::COOKIE, &session.cookie_header)
        .json(&json!({ "name": "Missing CSRF", "slug": format!("m4-{}", Uuid::new_v4()) }))
        .send()
        .await
        .expect("create org missing csrf");
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

    let wrong_csrf = client
        .post(format!("{base_url}/api/v1/orgs"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", "wrong-csrf")
        .json(&json!({ "name": "Wrong CSRF", "slug": format!("m4-{}", Uuid::new_v4()) }))
        .send()
        .await
        .expect("create org wrong csrf");
    assert_eq!(wrong_csrf.status(), StatusCode::FORBIDDEN);

    let fetched = client
        .get(format!("{base_url}/api/v1/orgs/{org_id}"))
        .header(header::COOKIE, &session.cookie_header)
        .send()
        .await
        .expect("get org");
    let fetched_status = fetched.status();
    let fetched_body: Value = fetched.json().await.expect("get org json");
    log.record(format!(
        "get org status: {fetched_status}, body: {fetched_body}"
    ));
    assert_eq!(fetched_status, StatusCode::OK);
    assert_eq!(fetched_body["id"], org_id);

    handle.abort();
}

#[tokio::test]
async fn hosted_passkey_and_totp_require_tokens_and_challenges() {
    let mut log = TestLog::new("hosted-passkey-and-totp-state");
    let (base_url, handle) = spawn_hosted_server().await;
    let client = Client::new();
    let session = signup_and_signin(&client, &base_url, &mut log).await;
    let passkey_credential = "m4-local-virtual-authenticator-attestation";

    let no_token_options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/options"
        ))
        .json(&json!({ "displayName": "M4 Readiness Passkey" }))
        .send()
        .await
        .expect("registration options without token");
    log.record(format!(
        "registration options without token status: {}",
        no_token_options.status()
    ));
    assert_eq!(no_token_options.status(), StatusCode::UNAUTHORIZED);

    let verify_before_options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/verify"
        ))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(
            &json!({ "challengeId": Uuid::new_v4().to_string(), "credential": passkey_credential }),
        )
        .send()
        .await
        .expect("registration verify before options");
    assert_eq!(verify_before_options.status(), StatusCode::BAD_REQUEST);

    let options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/options"
        ))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "displayName": "M4 Readiness Passkey" }))
        .send()
        .await
        .expect("registration options");
    let options_status = options.status();
    let options_body: Value = options.json().await.expect("registration options json");
    log.record(format!(
        "registration options status: {options_status}, body: {options_body}"
    ));
    assert_eq!(options_status, StatusCode::OK);
    let registration_challenge = options_body["challenge"]
        .as_str()
        .filter(|value| !value.is_empty())
        .expect("registration challenge")
        .to_string();

    let missing_registration_challenge = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/verify"
        ))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "credential": passkey_credential }))
        .send()
        .await
        .expect("registration verify missing challenge");
    assert_eq!(
        missing_registration_challenge.status(),
        StatusCode::BAD_REQUEST
    );

    let verify = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/verify"
        ))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "challengeId": registration_challenge, "credential": passkey_credential }))
        .send()
        .await
        .expect("registration verify");
    assert_eq!(verify.status(), StatusCode::CREATED);

    let registration_replay = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/verify"
        ))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "challengeId": registration_challenge, "credential": passkey_credential }))
        .send()
        .await
        .expect("registration verify replay");
    assert_eq!(registration_replay.status(), StatusCode::BAD_REQUEST);

    let auth_verify_before_options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/verify"
        ))
        .json(
            &json!({ "challengeId": Uuid::new_v4().to_string(), "credential": passkey_credential }),
        )
        .send()
        .await
        .expect("auth verify before options");
    assert_eq!(auth_verify_before_options.status(), StatusCode::BAD_REQUEST);

    let auth_options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/options"
        ))
        .json(&json!({ "userHint": "m4" }))
        .send()
        .await
        .expect("auth options");
    let auth_options_status = auth_options.status();
    let auth_options_body: Value = auth_options.json().await.expect("auth options json");
    assert_eq!(auth_options_status, StatusCode::OK);
    assert!(
        auth_options_body["publicKey"]["challenge"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    let auth_challenge =
        auth_options_body["challenge"].as_str().expect("auth challenge").to_string();

    let auth_wrong_credential = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/verify"
        ))
        .json(&json!({ "challengeId": auth_challenge, "credential": "wrong-credential" }))
        .send()
        .await
        .expect("auth verify wrong credential");
    assert_eq!(auth_wrong_credential.status(), StatusCode::BAD_REQUEST);

    let auth_options_after_wrong = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/options"
        ))
        .json(&json!({ "userHint": "m4" }))
        .send()
        .await
        .expect("auth options after wrong credential");
    let auth_options_after_wrong_body: Value =
        auth_options_after_wrong.json().await.expect("auth options after wrong json");
    let auth_challenge = auth_options_after_wrong_body["challenge"]
        .as_str()
        .expect("auth challenge after wrong")
        .to_string();

    let auth_verify = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/verify"
        ))
        .json(&json!({ "challengeId": auth_challenge, "credential": passkey_credential }))
        .send()
        .await
        .expect("auth verify");
    let auth_verify_status = auth_verify.status();
    let auth_verify_headers = auth_verify.headers().clone();
    let auth_verify_body: Value = auth_verify.json().await.expect("auth verify json");
    log.record(format!(
        "auth verify status: {auth_verify_status}, body: {auth_verify_body}"
    ));
    assert_eq!(auth_verify_status, StatusCode::OK);
    assert!(auth_verify_body.get("accessToken").is_none());
    assert!(response_cookie(&auth_verify_headers, "ah_hosted_session").contains("HttpOnly"));

    let auth_replay = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/verify"
        ))
        .json(&json!({ "challengeId": auth_challenge, "credential": passkey_credential }))
        .send()
        .await
        .expect("auth verify replay");
    assert_eq!(auth_replay.status(), StatusCode::BAD_REQUEST);

    let factor_verify_before_challenge = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({
            "method": "passkey",
            "challengeId": Uuid::new_v4().to_string(),
            "credential": passkey_credential
        }))
        .send()
        .await
        .expect("2fa verify before challenge");
    assert_eq!(
        factor_verify_before_challenge.status(),
        StatusCode::BAD_REQUEST
    );

    let factor_wrong_challenge = client
        .post(format!("{base_url}/api/v1/auth/2fa/challenge"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "method": "passkey" }))
        .send()
        .await
        .expect("2fa wrong credential challenge");
    assert_eq!(factor_wrong_challenge.status(), StatusCode::OK);
    let factor_wrong_challenge_body: Value =
        factor_wrong_challenge.json().await.expect("2fa wrong challenge json");
    let factor_wrong_challenge_id = factor_wrong_challenge_body["challengeId"]
        .as_str()
        .expect("2fa wrong challenge id")
        .to_string();

    let factor_wrong_credential = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({
            "method": "passkey",
            "challengeId": factor_wrong_challenge_id,
            "credential": "wrong-2fa-credential"
        }))
        .send()
        .await
        .expect("2fa wrong credential");
    assert_eq!(factor_wrong_credential.status(), StatusCode::BAD_REQUEST);

    let factor_wrong_replay = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({
            "method": "passkey",
            "challengeId": factor_wrong_challenge_id,
            "credential": passkey_credential
        }))
        .send()
        .await
        .expect("2fa wrong credential replay");
    assert_eq!(factor_wrong_replay.status(), StatusCode::BAD_REQUEST);

    let factor_challenge = client
        .post(format!("{base_url}/api/v1/auth/2fa/challenge"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "method": "passkey" }))
        .send()
        .await
        .expect("2fa challenge");
    assert_eq!(factor_challenge.status(), StatusCode::OK);
    let factor_challenge_body: Value = factor_challenge.json().await.expect("2fa challenge json");
    let factor_challenge_id = factor_challenge_body["challengeId"]
        .as_str()
        .expect("2fa challenge id")
        .to_string();

    let factor_verify = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({
            "method": "passkey",
            "challengeId": factor_challenge_id,
            "credential": passkey_credential
        }))
        .send()
        .await
        .expect("2fa verify");
    assert_eq!(factor_verify.status(), StatusCode::OK);

    let factor_replay = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({
            "method": "passkey",
            "challengeId": factor_challenge_id,
            "credential": passkey_credential
        }))
        .send()
        .await
        .expect("2fa replay");
    assert_eq!(factor_replay.status(), StatusCode::BAD_REQUEST);

    let totp_verify_before_enroll = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "code": "000000" }))
        .send()
        .await
        .expect("totp verify before enroll");
    assert_eq!(totp_verify_before_enroll.status(), StatusCode::BAD_REQUEST);

    let totp_enroll = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/enroll"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({}))
        .send()
        .await
        .expect("totp enroll");
    let totp_enroll_status = totp_enroll.status();
    let totp_enroll_body: Value = totp_enroll.json().await.expect("totp enroll json");
    log.record(format!(
        "totp enroll status: {totp_enroll_status}, body: {totp_enroll_body}"
    ));
    assert_eq!(totp_enroll_status, StatusCode::OK);
    assert!(totp_enroll_body["secret"].as_str().is_some_and(|value| !value.is_empty()));

    let totp_wrong = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "code": "999999" }))
        .send()
        .await
        .expect("totp wrong");
    assert_eq!(totp_wrong.status(), StatusCode::BAD_REQUEST);

    let totp_verify = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/verify"))
        .header(header::COOKIE, &session.cookie_header)
        .header("x-csrf-token", &session.csrf_token)
        .json(&json!({ "code": "000000" }))
        .send()
        .await
        .expect("totp verify");
    assert_eq!(totp_verify.status(), StatusCode::OK);

    handle.abort();
}

#[tokio::test]
async fn hosted_browser_aliases_redirect_before_tenant_auth() {
    let mut log = TestLog::new("hosted-browser-redirects");
    let (base_url, handle) = spawn_hosted_server().await;
    let client = Client::builder().redirect(Policy::none()).build().expect("redirectless client");

    for host in [
        "agent-harbor.local",
        "www.agent-harbor.local",
        "dev.agent-harbor.local",
        "www.dev.agent-harbor.local",
    ] {
        let response = client
            .get(format!("{base_url}/"))
            .header("Host", host)
            .send()
            .await
            .expect("browser alias request");
        log.record(format!(
            "host {host} status: {}, location: {:?}",
            response.status(),
            response.headers().get("location")
        ));
        assert!(response.status().is_redirection());
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location == "/auth/login" || location == "/auth/signin");
    }

    handle.abort();
}

#[tokio::test]
async fn hosted_identity_fixtures_are_explicitly_gated() {
    let mut log = TestLog::new("hosted-identity-fixtures-gated");
    let (base_url, handle) = spawn_hosted_server_with_fixtures(false).await;
    let client = Client::new();

    let signup = client
        .post(format!("{base_url}/api/v1/auth/signup"))
        .json(&json!({
            "email": format!("m4-{}@agent-harbor.local", Uuid::new_v4()),
            "password": "CorrectHorseBatteryStaple1!",
        }))
        .send()
        .await
        .expect("signup with fixtures disabled");
    log.record(format!(
        "signup with fixtures disabled: {}",
        signup.status()
    ));
    assert_eq!(signup.status(), StatusCode::NOT_FOUND);

    handle.abort();
}

#[tokio::test]
async fn hosted_signin_bad_password_attempts_are_rate_limited() {
    let mut log = TestLog::new("hosted-signin-rate-limit");
    let (base_url, handle) = spawn_hosted_server().await;
    let client = Client::new();
    let email = format!("m4-{}@agent-harbor.local", Uuid::new_v4());
    let password = "CorrectHorseBatteryStaple1!";

    let signup = client
        .post(format!("{base_url}/api/v1/auth/signup"))
        .json(&json!({
            "email": email,
            "password": password,
            "name": "M4 Readiness",
        }))
        .send()
        .await
        .expect("signup before rate limit");
    assert_eq!(signup.status(), StatusCode::CREATED);

    let mut statuses = Vec::new();
    for _ in 0..6 {
        let response = client
            .post(format!("{base_url}/api/v1/auth/signin"))
            .json(&json!({ "email": email, "password": "wrong-password" }))
            .send()
            .await
            .expect("bad signin attempt");
        statuses.push(response.status());
    }
    log.record(format!("bad signin statuses: {statuses:?}"));
    assert!(statuses[..5].iter().all(|status| *status == StatusCode::UNAUTHORIZED));
    assert_eq!(statuses[5], StatusCode::TOO_MANY_REQUESTS);

    handle.abort();
}

#[tokio::test]
async fn hosted_signup_same_email_attempts_reach_rate_limit() {
    let mut log = TestLog::new("hosted-signup-rate-limit");
    let (base_url, handle) = spawn_hosted_server().await;
    let client = Client::new();
    let email = format!("m4-{}@agent-harbor.local", Uuid::new_v4());
    let password = "CorrectHorseBatteryStaple1!";

    let first_signup = client
        .post(format!("{base_url}/api/v1/auth/signup"))
        .json(&json!({
            "email": email,
            "password": password,
            "name": "M4 Readiness",
        }))
        .send()
        .await
        .expect("initial signup");
    assert_eq!(first_signup.status(), StatusCode::CREATED);

    let mut statuses = Vec::new();
    for _ in 0..6 {
        let response = client
            .post(format!("{base_url}/api/v1/auth/signup"))
            .json(&json!({
                "email": email,
                "password": password,
                "name": "M4 Duplicate",
            }))
            .send()
            .await
            .expect("duplicate signup attempt");
        statuses.push(response.status());
    }
    log.record(format!("duplicate signup statuses: {statuses:?}"));
    assert!(statuses[..5].iter().all(|status| *status == StatusCode::BAD_REQUEST));
    assert_eq!(statuses[5], StatusCode::TOO_MANY_REQUESTS);

    handle.abort();
}

#[tokio::test]
async fn hosted_identity_provider_starts_and_saml_acs_validate_state_and_signatures() {
    let mut log = TestLog::new("hosted-identity-provider-starts");
    let (base_url, handle) = spawn_hosted_server().await;
    let client = Client::new();

    let github = client
        .post(format!("{base_url}/api/v1/auth/oauth/github"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/oauth/github/callback" }))
        .send()
        .await
        .expect("github oauth start");
    let github_status = github.status();
    let github_body: Value = github.json().await.expect("github oauth json");
    log.record(format!(
        "github oauth status: {github_status}, body: {github_body}"
    ));
    assert_eq!(github_status, StatusCode::OK);
    let github_url = github_body["authorizationUrl"].as_str().expect("github authorizationUrl");
    assert!(github_url.starts_with("http://identity.agent-harbor.local/social/github?"));
    assert!(github_url.contains("redirect_uri="));
    assert!(github_url.contains("state="));
    let github_state = query_param(github_url, "state");
    assert!(!github_state.is_empty());

    let github_unknown = client
        .get(format!(
            "{base_url}/api/v1/auth/oauth/github/callback?code=fixture-code&state={}",
            Uuid::new_v4()
        ))
        .send()
        .await
        .expect("github unknown state callback");
    assert_eq!(github_unknown.status(), StatusCode::BAD_REQUEST);

    let github_malformed = client
        .get(format!(
            "{base_url}/api/v1/auth/oauth/github/callback?code=fixture-code&state=not-a-uuid"
        ))
        .send()
        .await
        .expect("github malformed state callback");
    assert_eq!(github_malformed.status(), StatusCode::BAD_REQUEST);

    let github_callback = client
        .get(format!(
            "{base_url}/api/v1/auth/oauth/github/callback?code=fixture-code&state={github_state}&redirectUri=https%3A%2F%2Fevil.example%2Fcallback"
        ))
        .send()
        .await
        .expect("github callback");
    let github_callback_status = github_callback.status();
    let github_callback_body: Value = github_callback.json().await.expect("github callback json");
    log.record(format!(
        "github callback status: {github_callback_status}, body: {github_callback_body}"
    ));
    assert_eq!(github_callback_status, StatusCode::OK);
    assert_eq!(github_callback_body["provider"], "github");
    assert_eq!(
        github_callback_body["redirectUri"],
        "http://app.agent-harbor.local/auth/oauth/github/callback"
    );
    assert_eq!(github_callback_body["stateAccepted"], true);

    let github_replay = client
        .get(format!(
            "{base_url}/api/v1/auth/oauth/github/callback?code=fixture-code&state={github_state}"
        ))
        .send()
        .await
        .expect("github replay callback");
    assert_eq!(github_replay.status(), StatusCode::BAD_REQUEST);

    let github_unsafe_redirect = client
        .post(format!("{base_url}/api/v1/auth/oauth/github"))
        .json(&json!({ "redirectUri": "https://evil.example/callback" }))
        .send()
        .await
        .expect("github unsafe redirect");
    assert_eq!(github_unsafe_redirect.status(), StatusCode::BAD_REQUEST);

    let oidc = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/oidc/start"))
        .json(&json!({
            "email": "m4@agent-harbor.local",
            "redirectUri": "http://app.agent-harbor.local/auth/sso/oidc/callback"
        }))
        .send()
        .await
        .expect("oidc start");
    let oidc_status = oidc.status();
    let oidc_body: Value = oidc.json().await.expect("oidc json");
    log.record(format!("oidc status: {oidc_status}, body: {oidc_body}"));
    assert_eq!(oidc_status, StatusCode::OK);
    let oidc_url = oidc_body["authorizationUrl"].as_str().expect("oidc authorizationUrl");
    assert!(oidc_url.starts_with("http://identity.agent-harbor.local/enterprise/oidc/acme/start?"));
    assert!(oidc_url.contains("login_hint=m4%40agent-harbor.local"));
    let oidc_state = query_param(oidc_url, "state");
    assert!(!oidc_state.is_empty());

    let oidc_unknown = client
        .get(format!(
            "{base_url}/api/v1/auth/sso/acme/oidc/callback?code=fixture-code&state={}",
            Uuid::new_v4()
        ))
        .send()
        .await
        .expect("oidc unknown state callback");
    assert_eq!(oidc_unknown.status(), StatusCode::BAD_REQUEST);

    let oidc_malformed = client
        .get(format!(
            "{base_url}/api/v1/auth/sso/acme/oidc/callback?code=fixture-code&state=not-a-uuid"
        ))
        .send()
        .await
        .expect("oidc malformed state callback");
    assert_eq!(oidc_malformed.status(), StatusCode::BAD_REQUEST);

    let oidc_wrong_provider = client
        .get(format!(
            "{base_url}/api/v1/auth/sso/other/oidc/callback?code=fixture-code&state={oidc_state}"
        ))
        .send()
        .await
        .expect("oidc wrong provider callback");
    assert_eq!(oidc_wrong_provider.status(), StatusCode::BAD_REQUEST);

    let oidc_callback = client
        .get(format!(
            "{base_url}/api/v1/auth/sso/acme/oidc/callback?code=fixture-code&state={oidc_state}&redirectUri=https%3A%2F%2Fevil.example%2Fcallback"
        ))
        .send()
        .await
        .expect("oidc callback");
    let oidc_callback_status = oidc_callback.status();
    let oidc_callback_body: Value = oidc_callback.json().await.expect("oidc callback json");
    log.record(format!(
        "oidc callback status: {oidc_callback_status}, body: {oidc_callback_body}"
    ));
    assert_eq!(oidc_callback_status, StatusCode::OK);
    assert_eq!(oidc_callback_body["provider"], "acme");
    assert_eq!(
        oidc_callback_body["redirectUri"],
        "http://app.agent-harbor.local/auth/sso/oidc/callback"
    );
    assert_eq!(oidc_callback_body["stateAccepted"], true);

    let oidc_replay = client
        .get(format!(
            "{base_url}/api/v1/auth/sso/acme/oidc/callback?code=fixture-code&state={oidc_state}"
        ))
        .send()
        .await
        .expect("oidc replay callback");
    assert_eq!(oidc_replay.status(), StatusCode::BAD_REQUEST);

    let saml = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/start"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/sso/saml/callback" }))
        .send()
        .await
        .expect("saml start");
    let saml_status = saml.status();
    let saml_body: Value = saml.json().await.expect("saml json");
    log.record(format!("saml status: {saml_status}, body: {saml_body}"));
    assert_eq!(saml_status, StatusCode::OK);
    let saml_url = saml_body["authorizationUrl"].as_str().expect("saml authorizationUrl");
    assert!(saml_url.starts_with("http://identity.agent-harbor.local/enterprise/saml/acme/start?"));
    assert!(saml_url.contains("redirect_uri="));
    assert!(saml_url.contains("RelayState="));
    let relay_state = saml_body["relayState"].as_str().expect("relayState");
    assert_eq!(query_param(saml_url, "RelayState"), relay_state);
    let fixture_saml_response =
        saml_body["fixtureSamlResponse"].as_str().expect("fixtureSamlResponse");

    let malformed = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/acs"))
        .form(&[
            ("SAMLResponse", "arbitrary-saml-response"),
            ("RelayState", relay_state),
        ])
        .send()
        .await
        .expect("malformed saml acs");
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);

    let invalid_signature_start = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/start"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/sso/saml/callback" }))
        .send()
        .await
        .expect("saml start invalid signature");
    let invalid_signature_body: Value =
        invalid_signature_start.json().await.expect("invalid signature json");
    let invalid_signature_relay_state = invalid_signature_body["relayState"]
        .as_str()
        .expect("invalid signature relayState");
    let invalid_signature_response = tamper_saml_signature(
        invalid_signature_body["fixtureSamlResponse"]
            .as_str()
            .expect("invalid signature fixture response"),
    );
    let invalid_signature = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/acs"))
        .form(&[
            ("SAMLResponse", invalid_signature_response.as_str()),
            ("RelayState", invalid_signature_relay_state),
        ])
        .send()
        .await
        .expect("invalid signature saml acs");
    assert_eq!(invalid_signature.status(), StatusCode::BAD_REQUEST);

    let invalid_audience_start = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/start"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/sso/saml/callback" }))
        .send()
        .await
        .expect("saml start invalid audience");
    let invalid_audience_body: Value =
        invalid_audience_start.json().await.expect("invalid audience json");
    let invalid_audience_relay_state = invalid_audience_body["relayState"]
        .as_str()
        .expect("invalid audience relayState");
    let invalid_audience_response = invalid_audience_body["fixtureSamlResponse"]
        .as_str()
        .expect("invalid audience fixture response")
        .replace(
            "audience=agent-harbor-hosted-fixture",
            "audience=other-audience",
        );
    let invalid_audience = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/acs"))
        .form(&[
            ("SAMLResponse", invalid_audience_response.as_str()),
            ("RelayState", invalid_audience_relay_state),
        ])
        .send()
        .await
        .expect("invalid audience saml acs");
    assert_eq!(invalid_audience.status(), StatusCode::BAD_REQUEST);

    let invalid_recipient_start = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/start"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/sso/saml/callback" }))
        .send()
        .await
        .expect("saml start invalid recipient");
    let invalid_recipient_body: Value =
        invalid_recipient_start.json().await.expect("invalid recipient json");
    let invalid_recipient_relay_state = invalid_recipient_body["relayState"]
        .as_str()
        .expect("invalid recipient relayState");
    let invalid_recipient_response = invalid_recipient_body["fixtureSamlResponse"]
        .as_str()
        .expect("invalid recipient fixture response")
        .replace(
            "recipient=/api/v1/auth/sso/acme/saml/acs",
            "recipient=/api/v1/auth/sso/other/saml/acs",
        );
    let invalid_recipient = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/acs"))
        .form(&[
            ("SAMLResponse", invalid_recipient_response.as_str()),
            ("RelayState", invalid_recipient_relay_state),
        ])
        .send()
        .await
        .expect("invalid recipient saml acs");
    assert_eq!(invalid_recipient.status(), StatusCode::BAD_REQUEST);

    let saml_success_start = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/start"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/sso/saml/callback" }))
        .send()
        .await
        .expect("saml start for success");
    let saml_success_body: Value = saml_success_start.json().await.expect("saml success json");
    let success_relay_state = saml_success_body["relayState"].as_str().expect("success relayState");
    let success_saml_response = saml_success_body["fixtureSamlResponse"]
        .as_str()
        .expect("success fixture response");
    let acs = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/acs"))
        .form(&[
            ("SAMLResponse", success_saml_response),
            ("RelayState", success_relay_state),
        ])
        .send()
        .await
        .expect("saml acs");
    assert_eq!(acs.status(), StatusCode::OK);

    let replay = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/acs"))
        .form(&[
            ("SAMLResponse", success_saml_response),
            ("RelayState", success_relay_state),
        ])
        .send()
        .await
        .expect("saml replay");
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);

    let wrong_provider_start = client
        .post(format!("{base_url}/api/v1/auth/sso/acme/saml/start"))
        .json(&json!({ "redirectUri": "http://app.agent-harbor.local/auth/sso/saml/callback" }))
        .send()
        .await
        .expect("saml start wrong provider");
    let wrong_provider_body: Value =
        wrong_provider_start.json().await.expect("wrong provider json");
    let wrong_provider_relay_state =
        wrong_provider_body["relayState"].as_str().expect("wrong provider relayState");
    let wrong_provider = client
        .post(format!("{base_url}/api/v1/auth/sso/other/saml/acs"))
        .form(&[
            ("SAMLResponse", fixture_saml_response),
            ("RelayState", wrong_provider_relay_state),
        ])
        .send()
        .await
        .expect("saml wrong provider");
    assert_eq!(wrong_provider.status(), StatusCode::BAD_REQUEST);

    handle.abort();
}

fn query_param(url: &str, name: &str) -> String {
    Url::parse(url)
        .expect("valid URL")
        .query_pairs()
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
        .unwrap_or_default()
}

fn tamper_saml_signature(saml_response: &str) -> String {
    let (payload, _) = saml_response.rsplit_once("signature=").expect("fixture signature");
    format!("{payload}signature=invalid-signature")
}
