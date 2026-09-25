// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic Rust coverage for the mock credential-provider server.
//!
//! These exercise every provider-class login page, the token-mint endpoint,
//! the reset simulation, and each runtime toggle (expiry / 2FA / drift /
//! failure / usage-exhausted) directly over HTTP against a loopback-bound
//! instance — no browser, no network, no real provider. The browser-driven
//! navigate→submit→token proof lives in the Playwright harness
//! (`e2e_mock_provider_serves_login_and_mints_token`); this file guarantees the
//! server contract independently of Chromium availability.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ah_cred_test_server::{AppState, MintedToken, PROVIDER_CLASSES, ServerConfig, serve};

async fn start(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let state = AppState::new(config);
    let (local, handle) = serve(addr, state).await.expect("serve");
    (format!("http://{local}"), handle)
}

fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

#[tokio::test]
async fn serves_each_provider_class_login_page() {
    let (base, handle) = start(ServerConfig::default()).await;
    let client = reqwest::Client::new();
    for class in PROVIDER_CLASSES {
        let resp = client.get(format!("{base}/{class}/login")).send().await.expect("get");
        assert_eq!(resp.status(), 200, "login page for {class}");
        let body = resp.text().await.expect("body");
        assert!(
            body.contains("data-testid=\"login-title\""),
            "class {class} title"
        );
    }
    // Unknown classes 404.
    let resp = client.get(format!("{base}/bogus/login")).send().await.expect("get");
    assert_eq!(resp.status(), 404);
    handle.abort();
}

#[tokio::test]
async fn mint_endpoint_returns_token_and_honors_expiry() {
    // Default: token valid (expires in the future).
    let (base, handle) = start(ServerConfig::default()).await;
    let client = reqwest::Client::new();
    let token: MintedToken = client
        .post(format!("{base}/api/token"))
        .json(&serde_json::json!({"class": "password"}))
        .send()
        .await
        .expect("mint")
        .json()
        .await
        .expect("json");
    assert!(token.access_token.starts_with("mock-password-token-"));
    let expires = chrono::DateTime::parse_from_rfc3339(&token.expires_at).expect("rfc3339");
    assert!(
        expires > chrono::Utc::now(),
        "default token must not be expired"
    );
    handle.abort();

    // Expiry toggle: minted tokens are already expired.
    let (base, handle) = start(ServerConfig {
        expired: true,
        ..ServerConfig::default()
    })
    .await;
    let token: MintedToken = client
        .post(format!("{base}/api/token"))
        .json(&serde_json::json!({"class": "password"}))
        .send()
        .await
        .expect("mint")
        .json()
        .await
        .expect("json");
    let expires = chrono::DateTime::parse_from_rfc3339(&token.expires_at).expect("rfc3339");
    assert!(
        expires < chrono::Utc::now(),
        "expiry toggle must backdate expires_at"
    );
    handle.abort();
}

#[tokio::test]
async fn password_login_completes_and_2fa_toggle_inserts_totp_step() {
    // No 2FA: POST login mints straight away (success page carries the token).
    let (base, handle) = start(ServerConfig::default()).await;
    let client = reqwest::Client::new(); // follows redirects
    let resp = client
        .post(format!("{base}/password/login"))
        .form(&[("username", "u"), ("password", "p")])
        .send()
        .await
        .expect("login");
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.expect("body");
    assert!(body.contains("data-testid=\"login-success\""));
    assert!(body.contains("mock-password-token-"));
    handle.abort();

    // 2FA required: POST login redirects to the TOTP page.
    let (base, handle) = start(ServerConfig {
        require_2fa: true,
        ..ServerConfig::default()
    })
    .await;
    let nrc = no_redirect_client();
    let resp = nrc
        .post(format!("{base}/password/login"))
        .form(&[("username", "u"), ("password", "p")])
        .send()
        .await
        .expect("login");
    assert_eq!(resp.status(), 303);
    let loc = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(loc, "/password/totp");
    // Completing the TOTP step then mints.
    let resp = reqwest::Client::new()
        .post(format!("{base}/password/totp"))
        .form(&[("code", "123456")])
        .send()
        .await
        .expect("totp");
    assert_eq!(resp.status(), 200);
    assert!(resp.text().await.unwrap().contains("data-testid=\"login-success\""));
    handle.abort();
}

#[tokio::test]
async fn email_verification_path_completes() {
    let (base, handle) = start(ServerConfig::default()).await;
    let nrc = no_redirect_client();
    // Submitting the email login redirects to the "check email" page.
    let resp = nrc
        .post(format!("{base}/email/login"))
        .form(&[("username", "u@example.com")])
        .send()
        .await
        .expect("login");
    assert_eq!(resp.status(), 303);
    let loc = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(loc, "/email/email-sent");
    // The email-sent page exposes the verification link; following it mints.
    let resp = reqwest::Client::new()
        .get(format!("{base}/email/verify?token=mock-email-token"))
        .send()
        .await
        .expect("verify");
    assert_eq!(resp.status(), 200);
    assert!(resp.text().await.unwrap().contains("data-testid=\"login-success\""));
    handle.abort();
}

#[tokio::test]
async fn failure_toggle_rejects_login() {
    let (base, handle) = start(ServerConfig {
        failure: true,
        ..ServerConfig::default()
    })
    .await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/password/login"))
        .form(&[("username", "u"), ("password", "p")])
        .send()
        .await
        .expect("login");
    assert_eq!(resp.status(), 401);
    assert!(resp.text().await.unwrap().contains("data-testid=\"login-error\""));
    handle.abort();
}

#[tokio::test]
async fn drift_toggle_rotates_tokens_and_reset_clears_exhaustion() {
    // Drift on: two mints yield DISTINCT tokens.
    let (base, handle) = start(ServerConfig {
        drift: true,
        ..ServerConfig::default()
    })
    .await;
    let client = reqwest::Client::new();
    let mint = |base: String| async move {
        let t: MintedToken = reqwest::Client::new()
            .post(format!("{base}/api/token"))
            .json(&serde_json::json!({"class": "oauth"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        t.access_token
    };
    let a = mint(base.clone()).await;
    let b = mint(base.clone()).await;
    assert_ne!(a, b, "drift must rotate the token");
    handle.abort();

    // Drift off: stable token across mints.
    let (base, handle) = start(ServerConfig::default()).await;
    let a = mint(base.clone()).await;
    let b = mint(base.clone()).await;
    assert_eq!(a, b, "non-drift token must be stable");
    handle.abort();

    // Usage exhausted: mint 429s until reset flips it back.
    let (base, handle) = start(ServerConfig {
        usage_exhausted: true,
        ..ServerConfig::default()
    })
    .await;
    let resp = client
        .post(format!("{base}/api/token"))
        .json(&serde_json::json!({"class": "password"}))
        .send()
        .await
        .expect("mint");
    assert_eq!(resp.status(), 429);
    let reset: serde_json::Value = client
        .post(format!("{base}/api/reset"))
        .send()
        .await
        .expect("reset")
        .json()
        .await
        .expect("json");
    assert_eq!(reset["reset"], serde_json::json!(true));
    let resp = client
        .post(format!("{base}/api/token"))
        .json(&serde_json::json!({"class": "password"}))
        .send()
        .await
        .expect("mint after reset");
    assert_eq!(resp.status(), 200, "reset must clear usage exhaustion");
    handle.abort();
}

#[tokio::test]
async fn config_endpoint_reads_and_writes_toggles() {
    let (base, handle) = start(ServerConfig::default()).await;
    let client = reqwest::Client::new();
    let cfg: ServerConfig = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!cfg.require_2fa);
    let updated: ServerConfig = client
        .post(format!("{base}/api/config"))
        .json(&ServerConfig {
            require_2fa: true,
            ..ServerConfig::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(updated.require_2fa, "runtime toggle must persist");
    // The password login now inserts the TOTP step.
    let nrc = no_redirect_client();
    let resp = nrc
        .post(format!("{base}/password/login"))
        .form(&[("username", "u"), ("password", "p")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303);
    handle.abort();
}
