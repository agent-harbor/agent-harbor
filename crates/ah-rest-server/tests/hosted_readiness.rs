// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hosted-mode local readiness contract tests.

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, auth::AuthConfig, config::PlatformConfig,
    mock_dependencies::MockServerDependencies,
};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use std::{
    fs::{File, metadata},
    io::Write,
    net::TcpListener,
    path::PathBuf,
    time::Duration,
};
use tokio::task::JoinHandle;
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

async fn signup_and_signin(client: &Client, base_url: &str, log: &mut TestLog) -> (String, Value) {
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
    let signin_body: Value = signin.json().await.expect("signin json");
    log.record(format!(
        "signin status: {signin_status}, body: {signin_body}"
    ));
    assert_eq!(signin_status, StatusCode::OK);
    let token = signin_body["accessToken"].as_str().expect("signin accessToken").to_string();
    (token, signin_body)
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

    let (token, signin_body) = signup_and_signin(&client, &base_url, &mut log).await;
    let claims = AuthConfig::with_jwt_secret(TEST_JWT_SECRET.to_string())
        .validate_jwt(&token)
        .expect("signin token validates");
    assert_eq!(claims.sub, signin_body["user"]["id"]);
    assert_eq!(
        claims.tenant_id.as_deref(),
        signin_body["tenantId"].as_str()
    );

    let org = client
        .post(format!("{base_url}/api/v1/orgs"))
        .bearer_auth(&token)
        .json(&json!({ "name": "M4 Readiness", "slug": format!("m4-{}", Uuid::new_v4()) }))
        .send()
        .await
        .expect("create org");
    let org_status = org.status();
    let org_body: Value = org.json().await.expect("org json");
    log.record(format!("create org status: {org_status}, body: {org_body}"));
    assert_eq!(org_status, StatusCode::CREATED);
    let org_id = org_body["id"].as_str().expect("org id");

    let fetched = client
        .get(format!("{base_url}/api/v1/orgs/{org_id}"))
        .bearer_auth(&token)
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
    let (token, _) = signup_and_signin(&client, &base_url, &mut log).await;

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
        .bearer_auth(&token)
        .json(&json!({ "credential": "m4-local-virtual-authenticator-attestation" }))
        .send()
        .await
        .expect("registration verify before options");
    assert_eq!(verify_before_options.status(), StatusCode::BAD_REQUEST);

    let options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/options"
        ))
        .bearer_auth(&token)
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
    assert!(options_body["challenge"].as_str().is_some_and(|value| !value.is_empty()));

    let verify = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/registration/verify"
        ))
        .bearer_auth(&token)
        .json(&json!({ "credential": "m4-local-virtual-authenticator-attestation" }))
        .send()
        .await
        .expect("registration verify");
    assert_eq!(verify.status(), StatusCode::CREATED);

    let auth_verify_before_options = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/verify"
        ))
        .json(&json!({ "credential": "m4-local-virtual-authenticator-assertion" }))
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

    let auth_verify = client
        .post(format!(
            "{base_url}/api/v1/auth/passkeys/authentication/verify"
        ))
        .json(&json!({ "credential": "m4-local-virtual-authenticator-assertion" }))
        .send()
        .await
        .expect("auth verify");
    let auth_verify_status = auth_verify.status();
    let auth_verify_body: Value = auth_verify.json().await.expect("auth verify json");
    log.record(format!(
        "auth verify status: {auth_verify_status}, body: {auth_verify_body}"
    ));
    assert_eq!(auth_verify_status, StatusCode::OK);
    assert!(auth_verify_body["accessToken"].as_str().is_some());

    let factor_verify_before_challenge = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .bearer_auth(&token)
        .json(&json!({
            "method": "passkey",
            "credential": "m4-local-virtual-authenticator-second-factor"
        }))
        .send()
        .await
        .expect("2fa verify before challenge");
    assert_eq!(
        factor_verify_before_challenge.status(),
        StatusCode::BAD_REQUEST
    );

    let factor_challenge = client
        .post(format!("{base_url}/api/v1/auth/2fa/challenge"))
        .bearer_auth(&token)
        .json(&json!({ "method": "passkey" }))
        .send()
        .await
        .expect("2fa challenge");
    assert_eq!(factor_challenge.status(), StatusCode::OK);

    let factor_verify = client
        .post(format!("{base_url}/api/v1/auth/2fa/verify"))
        .bearer_auth(&token)
        .json(&json!({
            "method": "passkey",
            "credential": "m4-local-virtual-authenticator-second-factor"
        }))
        .send()
        .await
        .expect("2fa verify");
    assert_eq!(factor_verify.status(), StatusCode::OK);

    let totp_verify_before_enroll = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/verify"))
        .bearer_auth(&token)
        .json(&json!({ "code": "000000" }))
        .send()
        .await
        .expect("totp verify before enroll");
    assert_eq!(totp_verify_before_enroll.status(), StatusCode::BAD_REQUEST);

    let totp_enroll = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/enroll"))
        .bearer_auth(&token)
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
        .bearer_auth(&token)
        .json(&json!({ "code": "999999" }))
        .send()
        .await
        .expect("totp wrong");
    assert_eq!(totp_wrong.status(), StatusCode::BAD_REQUEST);

    let totp_verify = client
        .post(format!("{base_url}/api/v1/auth/2fa/totp/verify"))
        .bearer_auth(&token)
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
async fn hosted_identity_provider_starts_return_local_fixture_urls() {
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

    handle.abort();
}
