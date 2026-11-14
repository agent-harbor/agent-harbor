// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet §3.1: the OSS single-user API-key → session exchange.
//!
//! Exercises `POST /api/v1/auth/api-key/session` and the `refresh_token` grant on
//! `POST /api/v1/auth/token` against a real in-process `ah-rest-server` running in
//! single-user mode with an API key and an HS256 session secret configured.

use std::sync::Arc;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::Value;

/// A single-user server carrying both an API key (to exchange) and a session
/// signing secret (to sign the session with) — the deployment shape the OSS
/// login flow requires. Both are generated per run.
async fn start_single_user_api_key_server(api_key: &str, jwt_secret: &str) -> RestHarness {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: Some(api_key.to_string()),
        jwt_secret: Some(jwt_secret.to_string()),
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

/// One decoded JWT segment (0 = header, 1 = payload). No signature check: the
/// server is what verifies; the test only inspects what the token claims.
fn jwt_segment(token: &str, index: usize) -> Value {
    use base64::Engine as _;
    let segment = token.split('.').nth(index).expect("the JWT has this segment");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(segment)
        .expect("the segment is base64url");
    serde_json::from_slice(&bytes).expect("the segment is JSON")
}

#[tokio::test]
async fn test_oss_api_key_session_exchange() {
    let api_key = format!("test-api-key-{}", uuid::Uuid::new_v4());
    let jwt_secret = format!("test-session-secret-{}", uuid::Uuid::new_v4());
    let harness = start_single_user_api_key_server(&api_key, &jwt_secret).await;
    let base = harness.rest_url.clone();
    let client = reqwest::Client::new();
    let exchange = format!("{base}/api/v1/auth/api-key/session");
    let executors = format!("{base}/api/v1/executors");
    let token_url = format!("{base}/api/v1/auth/token");

    // --- A wrong or missing API key yields 401 ---------------------------
    let wrong = client
        .post(&exchange)
        .header(reqwest::header::AUTHORIZATION, "ApiKey not-the-key")
        .json(&serde_json::json!({ "device_name": "server-a", "scopes": [] }))
        .send()
        .await
        .expect("send wrong-key exchange");
    assert_eq!(
        wrong.status(),
        StatusCode::UNAUTHORIZED,
        "a wrong API key must be rejected with 401"
    );
    let missing = client
        .post(&exchange)
        .json(&serde_json::json!({ "device_name": "server-a", "scopes": [] }))
        .send()
        .await
        .expect("send no-auth exchange");
    assert_eq!(
        missing.status(),
        StatusCode::UNAUTHORIZED,
        "a missing API key must be rejected with 401"
    );

    // --- The correct API key yields a JWT + refresh token ----------------
    let ok = client
        .post(&exchange)
        .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
        .json(&serde_json::json!({
            "device_name": "server-a",
            "scopes": ["executor.self_enroll", "sessions", "vault"],
        }))
        .send()
        .await
        .expect("send exchange");
    assert_eq!(
        ok.status(),
        StatusCode::OK,
        "a valid API key must mint a session"
    );
    let raw = ok.text().await.expect("read exchange body");
    let body: Value = serde_json::from_str(&raw).expect("decode exchange body");

    let access_token = body["access_token"].as_str().expect("access_token present").to_string();
    let refresh_token = body["refresh_token"].as_str().expect("refresh_token present").to_string();
    assert_eq!(body["token_type"].as_str(), Some("Bearer"));
    assert_eq!(
        body["expires_in"].as_i64(),
        Some(3600),
        "expires_in must be 3600s"
    );
    assert_eq!(
        body["user_id"].as_str(),
        Some("single-user"),
        "the session's subject is the deployment owner id"
    );
    assert_eq!(
        access_token.split('.').count(),
        3,
        "the access token must be a JWT"
    );
    assert_eq!(
        jwt_segment(&access_token, 0)["alg"].as_str(),
        Some("HS256"),
        "the session JWT is HS256"
    );
    assert_eq!(
        jwt_segment(&access_token, 1)["sub"].as_str(),
        Some("single-user"),
        "the JWT subject is the deployment owner id"
    );

    // --- The API key never appears in what the session store would hold --
    //
    // `ah login` stores exactly these tokens; none of them may embed the key
    // (nor the signing secret), or the key would land in the session file.
    for haystack in [&raw, &access_token, &refresh_token] {
        assert!(
            !haystack.contains(&api_key),
            "the API key leaked into the exchange output"
        );
        assert!(
            !haystack.contains(&jwt_secret),
            "the signing secret leaked into the exchange output"
        );
    }

    // --- The minted access token is a usable session --------------------
    let unauth = client.get(&executors).send().await.expect("send unauthenticated read");
    assert_eq!(
        unauth.status(),
        StatusCode::UNAUTHORIZED,
        "the server requires auth once an API key is configured"
    );
    let authed = client
        .get(&executors)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {access_token}"),
        )
        .send()
        .await
        .expect("send authed read");
    assert_eq!(
        authed.status(),
        StatusCode::OK,
        "the exchanged session JWT must authenticate a protected request"
    );

    // --- A refresh token is not an access token (and vice versa) ---------
    let replay = client
        .get(&executors)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {refresh_token}"),
        )
        .send()
        .await
        .expect("send refresh-as-bearer read");
    assert_eq!(
        replay.status(),
        StatusCode::UNAUTHORIZED,
        "a refresh token must not double as an access token"
    );
    let access_as_refresh = client
        .post(&token_url)
        .json(&serde_json::json!({ "grant_type": "refresh_token", "refresh_token": access_token }))
        .send()
        .await
        .expect("send access-as-refresh grant");
    assert_eq!(
        access_as_refresh.status(),
        StatusCode::UNAUTHORIZED,
        "an access token must not be spendable as a refresh token"
    );

    // --- The refresh_token grant renews the session ----------------------
    let refreshed = client
        .post(&token_url)
        .json(&serde_json::json!({ "grant_type": "refresh_token", "refresh_token": refresh_token }))
        .send()
        .await
        .expect("send refresh grant");
    assert_eq!(
        refreshed.status(),
        StatusCode::OK,
        "the refresh grant must succeed"
    );
    let refreshed_body: Value = refreshed.json().await.expect("decode refresh body");
    let new_access = refreshed_body["access_token"].as_str().expect("new access token");
    assert!(
        refreshed_body["refresh_token"].as_str().is_some_and(|token| !token.is_empty()),
        "the refresh grant returns a new refresh token"
    );
    assert_eq!(refreshed_body["user_id"].as_str(), Some("single-user"));
    let renewed = client
        .get(&executors)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {new_access}"),
        )
        .send()
        .await
        .expect("send renewed read");
    assert_eq!(
        renewed.status(),
        StatusCode::OK,
        "the renewed access token must authenticate"
    );

    // A non-refresh grant is a 400; a bad refresh token is a 401.
    let bad_grant = client
        .post(&token_url)
        .json(&serde_json::json!({ "grant_type": "password" }))
        .send()
        .await
        .expect("send bad grant");
    assert_eq!(bad_grant.status(), StatusCode::BAD_REQUEST);
    let bad_refresh = client
        .post(&token_url)
        .json(&serde_json::json!({ "grant_type": "refresh_token", "refresh_token": "nope" }))
        .send()
        .await
        .expect("send bad refresh");
    assert_eq!(bad_refresh.status(), StatusCode::UNAUTHORIZED);

    harness.shutdown();
}

/// Self-Hosted-Fleet § "Session renewal": every grant returns a pair distinct
/// from every earlier one. The grants below run back to back, so most of them
/// share a wall-clock second; before each token carried a per-grant `jti`
/// such grants were byte-identical (`exp` has one-second resolution and HS256
/// signing is deterministic), and a renewal could not be told from none.
#[tokio::test]
async fn test_oss_grants_in_one_second_return_distinct_pairs() {
    let api_key = format!("test-api-key-{}", uuid::Uuid::new_v4());
    let jwt_secret = format!("test-session-secret-{}", uuid::Uuid::new_v4());
    let harness = start_single_user_api_key_server(&api_key, &jwt_secret).await;
    let base = harness.rest_url.clone();
    let client = reqwest::Client::new();
    let exchange = format!("{base}/api/v1/auth/api-key/session");
    let token_url = format!("{base}/api/v1/auth/token");

    let mut pairs: Vec<(String, String)> = Vec::new();
    for _ in 0..2 {
        let body: Value = client
            .post(&exchange)
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
            .json(&serde_json::json!({ "device_name": "server-a", "scopes": [] }))
            .send()
            .await
            .expect("send exchange")
            .error_for_status()
            .expect("a valid API key mints a session")
            .json()
            .await
            .expect("decode exchange body");
        pairs.push((
            body["access_token"].as_str().expect("access_token").to_string(),
            body["refresh_token"].as_str().expect("refresh_token").to_string(),
        ));
    }
    // Two renewals spending the same refresh token: the grant is stateless,
    // so both succeed, and each must still return a pair of its own.
    let spent = pairs[0].1.clone();
    for _ in 0..2 {
        let body: Value = client
            .post(&token_url)
            .json(&serde_json::json!({ "grant_type": "refresh_token", "refresh_token": spent }))
            .send()
            .await
            .expect("send refresh grant")
            .error_for_status()
            .expect("the refresh grant succeeds")
            .json()
            .await
            .expect("decode refresh body");
        pairs.push((
            body["access_token"].as_str().expect("access_token").to_string(),
            body["refresh_token"].as_str().expect("refresh_token").to_string(),
        ));
    }

    let mut seen = std::collections::HashSet::new();
    for (access, refresh) in &pairs {
        assert!(
            seen.insert(access.clone()),
            "an access token was minted twice"
        );
        assert!(
            seen.insert(refresh.clone()),
            "a refresh token was minted twice"
        );
        let access_claims = jwt_segment(access, 1);
        let jti = access_claims["jti"].as_str().expect("the access token carries a jti");
        assert!(!jti.is_empty(), "the access token's jti is not empty");
        assert!(
            access_claims["iat"].as_u64().is_some(),
            "the access token carries an iat"
        );
        assert_eq!(
            jwt_segment(refresh, 1)["jti"].as_str(),
            Some(jti),
            "both tokens of one grant carry the grant's id"
        );
    }

    harness.shutdown();
}
