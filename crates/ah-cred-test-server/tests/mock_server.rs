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

/// Account Limits Dashboard AL2: the inference fixtures answer each presented
/// credential with its scripted status and limit headers, in both provider
/// shapes, and count the calls per scripted account.
#[tokio::test]
async fn inference_fixture_scripts_limit_headers_per_credential() {
    use ah_cred_test_server::inference::{
        CodexWindow, InferenceReply, InferenceScript, UnifiedWindow, codex_headers, unified_headers,
    };
    let (base, handle) = start(ServerConfig::default()).await;
    let client = reqwest::Client::new();
    let mut script = InferenceScript::default();
    script.by_credential.insert(
        "invented-credential-a".to_string(),
        InferenceReply::ok(unified_headers(&[UnifiedWindow {
            label: "5h",
            utilization: 0.72,
            reset_unix_secs: 1_760_000_000,
            status: "allowed",
        }]))
        .for_account("work-a"),
    );
    script.by_credential.insert(
        "invented-credential-b".to_string(),
        InferenceReply::rate_limited(codex_headers(&[CodexWindow {
            slot: "secondary",
            used_percent: 100.0,
            window_minutes: 10_080,
            reset_unix_secs: 1_760_000_600,
        }]))
        .for_account("work-b"),
    );
    let response = client
        .post(format!("{base}/api/inference/script"))
        .json(&script)
        .send()
        .await
        .expect("script");
    assert_eq!(response.status(), 204);

    let anthropic = client
        .post(format!("{base}/v1/messages"))
        .header("authorization", "Bearer invented-credential-a")
        .json(&serde_json::json!({"model": "m", "messages": []}))
        .send()
        .await
        .expect("messages");
    assert_eq!(anthropic.status(), 200);
    assert_eq!(
        anthropic.headers()["anthropic-ratelimit-unified-5h-utilization"],
        "0.72"
    );
    assert_eq!(
        anthropic.headers()["anthropic-ratelimit-unified-5h-reset"],
        "1760000000"
    );
    let body: serde_json::Value = anthropic.json().await.expect("message body");
    assert_eq!(body["type"], "message");

    let openai = client
        .post(format!("{base}/v1/chat/completions"))
        .header("x-api-key", "invented-credential-b")
        .json(&serde_json::json!({"model": "m", "messages": []}))
        .send()
        .await
        .expect("chat completions");
    assert_eq!(openai.status(), 429);
    assert_eq!(openai.headers()["x-codex-secondary-used-percent"], "100");
    assert_eq!(
        openai.headers()["x-codex-secondary-window-minutes"],
        "10080"
    );
    let error: serde_json::Value = openai.json().await.expect("error body");
    assert_eq!(error["error"]["type"], "usage_limit_reached");

    // An unscripted credential gets a bare 200 with no limit headers.
    let other = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", "unknown")
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("unscripted");
    assert_eq!(other.status(), 200);
    assert!(
        !other
            .headers()
            .keys()
            .any(|name| name.as_str().starts_with("anthropic-ratelimit"))
    );

    let calls: std::collections::BTreeMap<String, u64> = client
        .get(format!("{base}/api/inference/calls"))
        .send()
        .await
        .expect("calls")
        .json()
        .await
        .expect("calls body");
    assert_eq!(
        calls,
        std::collections::BTreeMap::from([
            ("unscripted".to_string(), 1),
            ("work-a".to_string(), 1),
            ("work-b".to_string(), 1),
        ])
    );
    let calls_text = serde_json::to_string(&calls).expect("serialize");
    assert!(!calls_text.contains("invented-credential"), "{calls_text}");
    handle.abort();
}

/// M20 CM3: the consent page, the approval and the organization-naming probe,
/// over plain HTTP (the browser-driven proof is `credentials_mint_cdp.rs`).
#[tokio::test]
async fn consent_page_issues_a_token_that_names_the_accounts_organization() {
    use ah_cred_test_server::consent::{ConsentScript, ConsentVariant};
    use ah_cred_test_server::soft_probe::{AcceptedCookie, SoftCredentialAcceptance};

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let state = AppState::new(ServerConfig::default());
    let (local, handle) = serve(addr, state.clone()).await.expect("serve");
    let base = format!("http://{local}");
    state.set_soft_credentials(SoftCredentialAcceptance {
        bearer: Default::default(),
        cookies: vec![AcceptedCookie {
            name: "sessionKey".into(),
            value: "alice-cookie".into(),
            account: "alice@example.test".into(),
        }],
    });
    state.set_consent_script(ConsentScript {
        orgs: [("alice@example.test".to_string(), "org-alice".to_string())].into(),
        variant: ConsentVariant::Normal,
    });
    let client = reqwest::Client::new();

    // Signed out: a login-required page, and an approval issues nothing.
    let body = client
        .get(format!("{base}/consent/token"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("consent-login-required") && !body.contains("consent-approve"));
    let body = client
        .post(format!("{base}/consent/token"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("consent-login-required") && !body.contains("issued-token"));
    assert!(state.consent_report().issued.is_empty());

    // Signed in: the page carries the contract hooks; the approval shows a token.
    let page = client
        .get(format!("{base}/consent/token"))
        .header("cookie", "sessionKey=alice-cookie")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("consent-account") && page.matches("consent-approve").count() == 1);
    let issued = client
        .post(format!("{base}/consent/token"))
        .header("cookie", "sessionKey=alice-cookie")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let start = issued.find("sk-ant-oat01-mock-").expect("a token is shown");
    let token: String = issued[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();

    // The probe answers the issued token with its account's organization, and
    // an unknown token without one.
    let probe = client
        .post(format!("{base}/v1/messages"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 200);
    assert_eq!(probe.headers()["anthropic-organization-id"], "org-alice");
    let unknown = client
        .post(format!("{base}/v1/messages"))
        .bearer_auth("sk-ant-oat01-mock-unknown")
        .send()
        .await
        .unwrap();
    assert!(unknown.headers().get("anthropic-organization-id").is_none());

    // Variants misbehave as scripted.
    state.set_consent_script(ConsentScript {
        orgs: Default::default(),
        variant: ConsentVariant::AmbiguousApprove,
    });
    let page = client
        .get(format!("{base}/consent/token"))
        .header("cookie", "sessionKey=alice-cookie")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(page.matches("data-testid=\"consent-approve\"").count(), 2);
    handle.abort();
}

/// Account Limits Dashboard AL8 (and AL14, AL20 for their endpoints): the
/// usage fixtures answer their default bodies to a bearer credential and 401
/// without one, answer a scripted drifted, throttled or gzip-encoded reply,
/// and count calls per endpoint.
#[tokio::test]
async fn usage_fixtures_serve_scripted_usage_bodies() {
    use ah_cred_test_server::usage::{
        UsageFixture, UsageReply, UsageScript, anthropic_usage_body, chatgpt_usage_body,
        copilot_user_body, deepseek_balance_body, gemini_load_code_assist_body, gemini_quota_body,
        minimax_remains_body, moonshot_balance_body, openrouter_key_body, zai_quota_limit_body,
    };
    use std::io::Read as _;

    let (base, handle) = start(ServerConfig::default()).await;
    // No automatic decompression: the gzip leg reads the encoded bytes.
    let client = reqwest::Client::builder().no_gzip().build().expect("client");
    let call = |fixture: UsageFixture, bearer: bool| {
        let request = match fixture {
            UsageFixture::Anthropic => client.get(format!("{base}/api/oauth/usage")),
            UsageFixture::Chatgpt => client.get(format!("{base}/backend-api/wham/usage")),
            UsageFixture::Gemini => client
                .post(format!("{base}/v1internal:retrieveUserQuota"))
                .json(&serde_json::json!({"project": "fixture-project"})),
            UsageFixture::GeminiLoadCodeAssist => client
                .post(format!("{base}/v1internal:loadCodeAssist"))
                .json(&serde_json::json!({"metadata": {"pluginType": "GEMINI"}})),
            UsageFixture::Copilot => client.get(format!("{base}/copilot_internal/user")),
            UsageFixture::OpenRouter => client.get(format!("{base}/api/v1/key")),
            UsageFixture::DeepSeek => client.get(format!("{base}/user/balance")),
            UsageFixture::Moonshot => client.get(format!("{base}/v1/users/me/balance")),
            UsageFixture::Zai => client.get(format!("{base}/api/monitor/usage/quota/limit")),
            UsageFixture::Minimax => {
                client.get(format!("{base}/v1/api/openplatform/coding_plan/remains"))
            }
        };
        let request = if bearer {
            request.bearer_auth("invented-usage-credential")
        } else {
            request
        };
        async move { request.send().await.expect("usage request") }
    };

    for (fixture, expected) in [
        (UsageFixture::Anthropic, anthropic_usage_body()),
        (UsageFixture::Chatgpt, chatgpt_usage_body()),
        (UsageFixture::Gemini, gemini_quota_body()),
        (
            UsageFixture::GeminiLoadCodeAssist,
            gemini_load_code_assist_body(),
        ),
        (UsageFixture::Copilot, copilot_user_body()),
        (UsageFixture::OpenRouter, openrouter_key_body()),
        (UsageFixture::DeepSeek, deepseek_balance_body()),
        (UsageFixture::Moonshot, moonshot_balance_body()),
        (UsageFixture::Zai, zai_quota_limit_body()),
        (UsageFixture::Minimax, minimax_remains_body()),
    ] {
        let response = call(fixture, true).await;
        assert_eq!(response.status(), 200, "{fixture:?}");
        let body: serde_json::Value = response.json().await.expect("usage body");
        assert_eq!(body, expected, "{fixture:?}");
        assert_eq!(call(fixture, false).await.status(), 401, "{fixture:?}");
    }

    let script = UsageScript::default()
        .with(UsageFixture::Anthropic, UsageReply::drifted())
        .with(UsageFixture::Chatgpt, UsageReply::throttled(120))
        .with(
            UsageFixture::Gemini,
            UsageReply::json(gemini_quota_body()).gzipped(),
        );
    let response = client
        .post(format!("{base}/api/usage/script"))
        .json(&script)
        .send()
        .await
        .expect("script");
    assert_eq!(response.status(), 204);

    let drifted: serde_json::Value =
        call(UsageFixture::Anthropic, true).await.json().await.expect("drifted body");
    assert!(drifted.get("five_hour").is_none());
    let throttled = call(UsageFixture::Chatgpt, true).await;
    assert_eq!(throttled.status(), 429);
    assert_eq!(throttled.headers()["retry-after"], "120");
    let gzipped = call(UsageFixture::Gemini, true).await;
    assert_eq!(gzipped.headers()["content-encoding"], "gzip");
    let encoded = gzipped.bytes().await.expect("gzip body");
    let mut decoded = String::new();
    flate2::read::GzDecoder::new(&encoded[..])
        .read_to_string(&mut decoded)
        .expect("a gzip body");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&decoded).expect("json"),
        gemini_quota_body()
    );

    // Setting the script resets the counts.
    let calls: std::collections::BTreeMap<String, u64> = client
        .get(format!("{base}/api/usage/calls"))
        .send()
        .await
        .expect("calls")
        .json()
        .await
        .expect("calls body");
    assert_eq!(
        calls,
        std::collections::BTreeMap::from([
            ("anthropic".to_string(), 1),
            ("chatgpt".to_string(), 1),
            ("gemini".to_string(), 1),
        ])
    );
    handle.abort();
}

/// Account Limits Dashboard AL12b: the providers' token endpoints only count
/// their calls and refuse every grant; a `GET` of the Gemini quota RPC (the
/// retired browser collector's request shape) is refused and counted under a
/// key of its own; and the Gemini RPCs keep their last request body.
#[tokio::test]
async fn usage_fixtures_count_token_calls_and_the_retired_quota_get() {
    use ah_cred_test_server::usage::{
        ANTHROPIC_OAUTH_TOKEN_CALLS, GEMINI_QUOTA_GET_CALLS, GITHUB_COPILOT_TOKEN_CALLS,
        GITHUB_OAUTH_TOKEN_CALLS, GOOGLE_OAUTH_TOKEN_CALLS, OPENAI_OAUTH_TOKEN_CALLS, UsageFixture,
    };

    let state = AppState::new(ServerConfig::default());
    let (address, handle) = ah_cred_test_server::serve(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        state.clone(),
    )
    .await
    .expect("serve the fixture");
    let base = format!("http://{address}");
    let client = reqwest::Client::new();

    for (path, key) in [
        ("/v1/oauth/token", ANTHROPIC_OAUTH_TOKEN_CALLS),
        ("/oauth/token", OPENAI_OAUTH_TOKEN_CALLS),
        ("/token", GOOGLE_OAUTH_TOKEN_CALLS),
    ] {
        let response = client
            .post(format!("{base}{path}"))
            .body("grant_type=refresh_token")
            .send()
            .await
            .expect("reach the token endpoint");
        assert_eq!(response.status(), 400, "{path} refuses every grant");
        assert_eq!(state.usage_calls().get(key).copied(), Some(1), "{path}");
    }
    // Milestone AL14: GitHub's OAuth token endpoint, and Copilot's token
    // exchange (either method), count their calls and grant nothing.
    let github = client
        .post(format!("{base}/login/oauth/access_token"))
        .body("grant_type=refresh_token")
        .send()
        .await
        .expect("reach GitHub's token endpoint");
    assert_eq!(github.status(), 400);
    assert_eq!(
        state.usage_calls().get(GITHUB_OAUTH_TOKEN_CALLS).copied(),
        Some(1)
    );
    for exchange in [
        client.get(format!("{base}/copilot_internal/v2/token")),
        client.post(format!("{base}/copilot_internal/v2/token")),
    ] {
        let response = exchange
            .bearer_auth("invented-github-token")
            .send()
            .await
            .expect("reach the token exchange");
        assert_eq!(response.status(), 401, "no Copilot token is minted");
    }
    assert_eq!(
        state.usage_calls().get(GITHUB_COPILOT_TOKEN_CALLS).copied(),
        Some(2)
    );

    let get = client
        .get(format!("{base}/v1internal:retrieveUserQuota"))
        .send()
        .await
        .expect("reach the quota RPC");
    assert_eq!(get.status(), 405, "the RPC is POST-only");
    let calls = state.usage_calls();
    assert_eq!(calls.get(GEMINI_QUOTA_GET_CALLS).copied(), Some(1));
    assert_eq!(calls.get("gemini"), None, "a GET is not a quota call");

    let body = serde_json::json!({"project": "fixture-project-al12b"});
    let post = client
        .post(format!("{base}/v1internal:retrieveUserQuota"))
        .bearer_auth("invented-usage-credential")
        .json(&body)
        .send()
        .await
        .expect("reach the quota RPC");
    assert_eq!(post.status(), 200);
    assert_eq!(state.usage_request_body(UsageFixture::Gemini), Some(body));
    handle.abort();
}
