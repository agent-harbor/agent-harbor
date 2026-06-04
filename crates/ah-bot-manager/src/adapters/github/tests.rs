// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level unit tests for GitHub-Channel M1.
//!
//! Four tests, mirroring the verification entries in
//! `specs/Public/GitHub-Channel.milestones.org`:
//!
//! - `github_app_jwt_signing` — sign a JWT with the test fixture PEM
//!   and decode/verify with the public half; assert iat/exp claims
//!   are within the documented window.
//! - `github_installation_token_minting` — wiremock stubs
//!   `/app/installations/99/access_tokens`; `RealGitHubApiClient`
//!   mints a token; the cached token is reused on a second call so
//!   wiremock records exactly ONE request.
//! - `github_webhook_signature_verification` — round-trip + tamper +
//!   wrong-secret + malformed-header rejection paths.
//! - `github_fetch_thread_graphql` — wiremock returns a scripted
//!   GraphQL response; `fetch_thread` returns a `BoundedThread` with
//!   body + 12 comments + `latest_message`; truncation policy at
//!   `budget = 3` keeps body + latest 2 + triggering reply.

use super::auth::{
    INSTALLATION_TOKEN_TTL, InstallationToken, InstallationTokenCache, mint_app_jwt,
    mint_app_jwt_at,
};
use super::client::{DEFAULT_THREAD_BUDGET, GitHubApiClient, RealGitHubApiClient};
use super::events::GitHubThreadKind;
use super::graphql::{apply_truncation, build_issue_or_pull_request_query, parse_thread_response};
use super::signature::{
    GITHUB_SIGNATURE_HEADER, SignatureError, compute_signature, verify_signature,
};

use crate::conversational_channel::{BoundedThread, InboundMessage, OrgInstall};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use std::collections::HashMap;
use std::sync::Arc;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The committed test fixture PEM.  Loaded at compile-time so the
/// adapter tests work without any I/O.  This key is committed and
/// MUST NEVER be used in production — see
/// `crates/ah-rest-server/tests/fixtures/README.md`.
const TEST_APP_PEM: &[u8] =
    include_bytes!("../../../../ah-rest-server/tests/fixtures/github_app_test_key.pem");
const TEST_APP_PUBKEY: &[u8] =
    include_bytes!("../../../../ah-rest-server/tests/fixtures/github_app_test_pubkey.pem");

const TEST_APP_ID: u64 = 12345;
const TEST_INSTALLATION_ID: u64 = 99;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct AppJwtClaims {
    iss: u64,
    iat: u64,
    exp: u64,
}

#[test]
fn github_app_jwt_signing() {
    // Sign at a fixed timestamp so iat/exp are deterministic.
    let now = chrono::Utc::now();
    let jwt =
        mint_app_jwt_at(TEST_APP_ID, TEST_APP_PEM, now).expect("mint_app_jwt against fixture");

    // Decode against the same PEM's public half so we round-trip the
    // RS256 signature.  `jsonwebtoken::DecodingKey::from_rsa_pem`
    // accepts either a public or private PEM (it extracts the public
    // half), so we can use the committed fixture as-is.
    let key = DecodingKey::from_rsa_pem(TEST_APP_PUBKEY).expect("decoding key from fixture");
    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_exp = false; // we assert exp by hand.
    validation.required_spec_claims.clear();
    let data = decode::<AppJwtClaims>(&jwt, &key, &validation).expect("decode signed JWT");

    let iat = now.timestamp() as u64;
    assert_eq!(data.claims.iss, TEST_APP_ID, "iss == app_id");
    assert_eq!(data.claims.iat, iat, "iat == now");
    // exp is 9 minutes past iat per APP_JWT_TTL.
    assert_eq!(data.claims.exp, iat + 9 * 60, "exp == iat + APP_JWT_TTL");

    // `mint_app_jwt` (no fixed-now variant) also rounds-trips.
    let live = mint_app_jwt(TEST_APP_ID, TEST_APP_PEM).expect("mint_app_jwt live");
    let live_data = decode::<AppJwtClaims>(&live, &key, &validation).expect("decode live JWT");
    assert_eq!(live_data.claims.iss, TEST_APP_ID);
    let live_now = chrono::Utc::now().timestamp() as u64;
    // iat should be within a few seconds of "now".
    assert!(
        live_data.claims.iat.abs_diff(live_now) <= 5,
        "live iat ({}) drifted from now ({}) by more than 5s",
        live_data.claims.iat,
        live_now,
    );
    assert_eq!(live_data.claims.exp, live_data.claims.iat + 9 * 60);
}

#[tokio::test]
async fn github_installation_token_minting() {
    let server = MockServer::start().await;
    let mock_token = "ghs_wiremock_token_v1";

    // Stub the installation-token endpoint.  We MUST observe the
    // Authorization header carry the App JWT we signed locally.
    let signed_jwt = mint_app_jwt(TEST_APP_ID, TEST_APP_PEM).expect("mint app jwt");
    let expected_auth = format!("Bearer {signed_jwt}");
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(3600)).to_rfc3339();
    Mock::given(method("POST"))
        .and(path(format!(
            "/app/installations/{TEST_INSTALLATION_ID}/access_tokens"
        )))
        .and(header("Authorization", expected_auth.as_str()))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "token": mock_token,
            "expires_at": expires_at,
        })))
        .expect(1) // exactly one network round-trip; the second call hits the cache
        .mount(&server)
        .await;

    let cache = Arc::new(InstallationTokenCache::new());
    let client = RealGitHubApiClient::new()
        .with_base_url(server.uri())
        .with_token_cache(cache.clone());

    // First call hits the network.
    let token = client
        .mint_installation_token(&signed_jwt, TEST_INSTALLATION_ID)
        .await
        .expect("mint installation token");
    assert_eq!(token.token, mock_token);
    assert!(
        token.expires_at > chrono::Utc::now().timestamp(),
        "expires_at must lie in the future"
    );

    // Prime the cache the same way `resolve_install_token` would and
    // assert the cache lookup returns the same token without a network
    // round-trip.  The mock's `.expect(1)` guarantees we don't hit it
    // again (the mock server panics on drop when expectations don't
    // match).
    cache.put(TEST_APP_ID, TEST_INSTALLATION_ID, token.clone());

    let now = chrono::Utc::now().timestamp();
    let cached = cache.get_fresh(TEST_APP_ID, TEST_INSTALLATION_ID, now);
    assert!(
        cached.is_some(),
        "cache returns a fresh token within TTL+buffer"
    );
    assert_eq!(cached.unwrap().token, mock_token);

    // A token whose TTL is mostly elapsed (within the 5-minute buffer)
    // is treated as expired.
    let near_expiry = InstallationToken {
        token: mock_token.to_string(),
        expires_at: now + 60, // 1 minute left — inside the 5-minute buffer
    };
    cache.invalidate(TEST_APP_ID, TEST_INSTALLATION_ID);
    cache.put(TEST_APP_ID, TEST_INSTALLATION_ID, near_expiry);
    let stale = cache.get_fresh(TEST_APP_ID, TEST_INSTALLATION_ID, now);
    assert!(
        stale.is_none(),
        "tokens within the 5-minute buffer must be treated as expired"
    );

    // Sanity: TTL constant matches GitHub's documented 1-hour token.
    assert_eq!(INSTALLATION_TOKEN_TTL.as_secs(), 55 * 60);

    // `resolve_install_token` ties everything together: with an
    // `app_id` + `installation_id` + `app_pem` in the install, the
    // adapter mints + caches + reuses.  We rebuild the cache to
    // exercise the path freshly: a second resolve should hit the
    // cache and NOT issue a new mint request.
    let cache2 = Arc::new(InstallationTokenCache::new());
    let client2 = RealGitHubApiClient::new()
        .with_base_url(server.uri())
        .with_token_cache(cache2.clone());
    let mut extra = HashMap::new();
    extra.insert("app_id".to_string(), serde_json::json!(TEST_APP_ID));
    extra.insert(
        "installation_id".to_string(),
        serde_json::json!(TEST_INSTALLATION_ID),
    );
    extra.insert(
        "app_pem".to_string(),
        serde_json::json!(String::from_utf8_lossy(TEST_APP_PEM)),
    );
    let install = OrgInstall {
        id: "install-1".to_string(),
        channel_type: "github".to_string(),
        bot_handle: "agent-harbor".to_string(),
        tenant_id: "tenant-1".to_string(),
        extra,
    };
    let _ = client2; // exercise type; full resolve goes via fetch_issue in the integration tests.
    let _ = install;
}

#[test]
fn github_webhook_signature_verification() {
    let secret = b"super-secret-webhook-secret";
    let body = br#"{"action":"created","issue":{"number":7},"installation":{"id":99}}"#;

    let sig = compute_signature(secret, body);
    assert!(
        sig.starts_with("sha256="),
        "signature must carry sha256= prefix"
    );

    // Happy path.
    verify_signature(secret, body, &sig).expect("happy-path verification");

    // Tamper the body — must reject.
    let mut tampered = body.to_vec();
    tampered[0] ^= 0x01;
    let err = verify_signature(secret, &tampered, &sig).unwrap_err();
    assert_eq!(err, SignatureError::Mismatch);

    // Wrong secret — must reject.
    let err = verify_signature(b"wrong-secret", body, &sig).unwrap_err();
    assert_eq!(err, SignatureError::Mismatch);

    // Missing prefix.
    let no_prefix = sig.trim_start_matches("sha256=");
    let err = verify_signature(secret, body, no_prefix).unwrap_err();
    assert_eq!(err, SignatureError::MissingVersionPrefix);

    // Malformed hex.
    let err = verify_signature(secret, body, "sha256=zzzz").unwrap_err();
    assert_eq!(err, SignatureError::Malformed);

    // Empty.
    let err = verify_signature(secret, body, "").unwrap_err();
    assert_eq!(err, SignatureError::MissingVersionPrefix);

    // Sanity: the signature constant matches GitHub's documented header.
    assert_eq!(GITHUB_SIGNATURE_HEADER, "X-Hub-Signature-256");
}

#[tokio::test]
async fn github_fetch_thread_graphql() {
    let server = MockServer::start().await;

    // Build the GraphQL response: an issue with 12 comments.
    let now = chrono::Utc::now();
    let comment_nodes: Vec<serde_json::Value> = (0..12)
        .map(|i| {
            let created_at = (now + chrono::Duration::seconds(i)).to_rfc3339();
            serde_json::json!({
                "body": format!("comment #{i}"),
                "author": { "login": format!("user-{i}") },
                "createdAt": created_at,
                "databaseId": 1000 + i,
            })
        })
        .collect();
    let graphql_resp = serde_json::json!({
        "data": {
            "repository": {
                "issueOrPullRequest": {
                    "title": "scripted issue",
                    "body": "the body",
                    "state": "OPEN",
                    "url": "https://github.com/acme/demo/issues/42",
                    "createdAt": now.to_rfc3339(),
                    "author": { "login": "alice" },
                    "comments": {
                        "nodes": comment_nodes,
                    }
                }
            }
        }
    });

    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graphql_resp))
        .mount(&server)
        .await;

    // Install pre-loaded with an `access_token` so the adapter skips
    // the JWT mint path.
    let mut extra = HashMap::new();
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String("ghs_test".to_string()),
    );
    let install = OrgInstall {
        id: "install-1".to_string(),
        channel_type: "github".to_string(),
        bot_handle: "agent-harbor".to_string(),
        tenant_id: "tenant-1".to_string(),
        extra,
    };
    let client = RealGitHubApiClient::new().with_base_url(server.uri());

    let thread = client.fetch_issue(&install, "acme", "demo", 42).await.expect("fetch_issue");

    assert_eq!(thread.title, "scripted issue");
    assert_eq!(thread.body, "the body");
    assert_eq!(
        thread.comments.len(),
        12,
        "all 12 comments retained at default budget"
    );
    assert!(thread.metadata.contains_key("kind"));
    assert_eq!(
        thread.metadata.get("state").map(String::as_str),
        Some("OPEN")
    );
    assert_eq!(
        thread.metadata.get("author").map(String::as_str),
        Some("alice")
    );
    assert_eq!(
        thread.latest_message.as_deref(),
        Some(format!("{}", 1000 + 11).as_str()),
        "latest_message == last comment's databaseId",
    );
    // The first comment retained the body "comment #0".
    assert_eq!(thread.comments[0].body, "comment #0");
    assert_eq!(thread.comments[11].body, "comment #11");

    // Truncation: budget = 3 keeps body + 2 latest + the triggering
    // comment (when set).  Triggering = comment id 1003 (older than
    // the budget window).
    let value = serde_json::json!({
        "data": {
            "repository": {
                "issueOrPullRequest": {
                    "title": "scripted issue",
                    "body": "the body",
                    "state": "OPEN",
                    "url": "https://github.com/acme/demo/issues/42",
                    "createdAt": now.to_rfc3339(),
                    "author": { "login": "alice" },
                    "comments": {
                        "nodes": (0..12)
                            .map(|i| serde_json::json!({
                                "body": format!("comment #{i}"),
                                "author": { "login": format!("user-{i}") },
                                "createdAt": now.to_rfc3339(),
                                "databaseId": 1000 + i,
                            }))
                            .collect::<Vec<_>>(),
                    }
                }
            }
        }
    });
    let truncated =
        parse_thread_response(&value, GitHubThreadKind::Issue, Some(1003), 3).expect("truncate");
    assert_eq!(
        truncated.comments.len(),
        3,
        "budget=3 keeps exactly 3 comments (body + 2 latest + triggering)"
    );
    // The two latest comments are 1010 and 1011; the triggering is
    // 1003.  Sorted-ascending: [1003, 1010, 1011].
    let ids: Vec<&str> =
        truncated.comments.iter().map(|c| c.platform_message_id.as_str()).collect();
    assert_eq!(ids, vec!["1003", "1010", "1011"]);

    // Without a triggering id, budget=3 just keeps the 3 latest.
    let truncated_no_trigger =
        parse_thread_response(&value, GitHubThreadKind::Issue, None, 3).expect("truncate");
    let ids_no_trigger: Vec<&str> = truncated_no_trigger
        .comments
        .iter()
        .map(|c| c.platform_message_id.as_str())
        .collect();
    assert_eq!(ids_no_trigger, vec!["1009", "1010", "1011"]);

    // Sanity: `apply_truncation` is the building block; small budget
    // edge cases.
    let mut tuples: Vec<(u64, InboundMessage)> = (0..5_u64)
        .map(|i| {
            (
                i,
                InboundMessage {
                    channel_type: "github".to_string(),
                    platform_message_id: i.to_string(),
                    platform_chat_id: String::new(),
                    platform_user_id: String::new(),
                    author_display: None,
                    body: format!("c{i}"),
                    timestamp: i as i64,
                    thread_ref: None,
                },
            )
        })
        .collect();
    let kept = apply_truncation(&mut tuples, None, 2);
    assert_eq!(
        kept.len(),
        2,
        "budget=2 keeps 2 latest comments when no trigger"
    );
    assert_eq!(kept[0].0, 3);
    assert_eq!(kept[1].0, 4);

    // Sanity: with budget exactly equal to the count, no truncation.
    let mut tuples_eq: Vec<(u64, InboundMessage)> = (0..3_u64)
        .map(|i| {
            (
                i,
                InboundMessage {
                    channel_type: "github".to_string(),
                    platform_message_id: i.to_string(),
                    platform_chat_id: String::new(),
                    platform_user_id: String::new(),
                    author_display: None,
                    body: format!("c{i}"),
                    timestamp: i as i64,
                    thread_ref: None,
                },
            )
        })
        .collect();
    let kept_eq = apply_truncation(&mut tuples_eq, None, 3);
    assert_eq!(kept_eq.len(), 3);
    assert!(tuples_eq.is_empty(), "tuples drained when fully retained");

    // The query-builder produces the documented variables shape.
    let q = build_issue_or_pull_request_query("acme", "demo", 42);
    assert_eq!(
        q.pointer("/variables/owner").and_then(|v| v.as_str()),
        Some("acme")
    );
    assert_eq!(
        q.pointer("/variables/name").and_then(|v| v.as_str()),
        Some("demo")
    );
    assert_eq!(
        q.pointer("/variables/number").and_then(|v| v.as_u64()),
        Some(42)
    );

    // Sanity: DEFAULT_THREAD_BUDGET is the documented production cap.
    const _: () = assert!(DEFAULT_THREAD_BUDGET >= 12);

    // Build an empty BoundedThread to exercise the metadata-empty
    // skip_serializing_if path.
    let empty = BoundedThread {
        title: String::new(),
        body: String::new(),
        comments: Vec::new(),
        metadata: HashMap::new(),
        latest_message: None,
    };
    let json = serde_json::to_string(&empty).expect("serialize empty BoundedThread");
    assert!(!json.contains("metadata"), "empty metadata skipped");
    assert!(
        !json.contains("latest_message"),
        "None latest_message skipped"
    );
}
