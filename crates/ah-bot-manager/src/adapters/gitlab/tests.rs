// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level unit tests for GitLab-Channel M1.
//!
//! Three tests, mirroring the verification entries in
//! `milestones/GitLab-Channel.milestones.org`:
//!
//! - `gitlab_oauth_token_refresh` — wiremock stubs `/oauth/token`
//!   returning a new access/refresh token; the adapter's
//!   `refresh_oauth_token` returns the new tokens.
//! - `gitlab_webhook_signature_verification_modern` — modern
//!   `webhook-signature` header round-trip + tamper + replay-window;
//!   legacy `X-Gitlab-Token` path also covered.
//! - `gitlab_fetch_thread_with_discussions` — wiremock returns a
//!   scripted GraphQL response with 3 discussions; the parser builds
//!   a `BoundedThread` with the discussions surfaced via
//!   `metadata["discussions"]`.

use super::auth::{GitLabRefreshedToken, refresh_oauth_token_against};
use super::client::{DEFAULT_THREAD_BUDGET, GitLabApiClient, GitLabError, RealGitLabApiClient};
use super::graphql::parse_thread_response;
use super::signature::{
    GITLAB_LEGACY_TOKEN_HEADER, GITLAB_SIGNATURE_HEADER, REPLAY_WINDOW_SECS, SignatureError,
    compute_signature, verify_signature,
};

use crate::conversational_channel::OrgInstall;
use std::collections::HashMap;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEST_CLIENT_ID: &str = "gitlab-client-id";
const TEST_CLIENT_SECRET: &str = "gitlab-client-secret-DO-NOT-USE";
const TEST_REFRESH_TOKEN: &str = "rt-old";
const NEW_ACCESS_TOKEN: &str = "at-new-v1";
const NEW_REFRESH_TOKEN: &str = "rt-new-v1";

fn install_with(base_url: &str, extra: HashMap<String, serde_json::Value>) -> OrgInstall {
    OrgInstall {
        id: "gitlab-install-1".to_string(),
        channel_type: "gitlab".to_string(),
        bot_handle: "ah-bot".to_string(),
        org_id: "tenant-1".to_string(),
        extra: {
            let mut m = extra;
            m.insert(
                "platform_base_url".to_string(),
                serde_json::Value::String(base_url.to_string()),
            );
            m
        },
    }
}

#[tokio::test]
async fn gitlab_oauth_token_refresh() {
    let server = MockServer::start().await;

    // Stub /oauth/token with the rotated tokens.  GitLab returns
    // expires_in in seconds (not expires_at).  Two calls in this test
    // hit the same endpoint (first via the core helper, second via
    // RealGitLabApiClient::refresh_oauth_token) — we expect exactly 2.
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!(
            "refresh_token={TEST_REFRESH_TOKEN}"
        )))
        .and(body_string_contains(format!("client_id={TEST_CLIENT_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": NEW_ACCESS_TOKEN,
            "refresh_token": NEW_REFRESH_TOKEN,
            "expires_in": 7200,
            "token_type": "Bearer",
            "scope": "openid profile email",
        })))
        .expect(2)
        .mount(&server)
        .await;

    // Drive the core auth helper directly first.
    let http = reqwest::Client::new();
    let token = refresh_oauth_token_against(
        &http,
        &format!("{}/oauth/token", server.uri()),
        TEST_CLIENT_ID,
        TEST_CLIENT_SECRET,
        TEST_REFRESH_TOKEN,
    )
    .await
    .expect("refresh succeeded");
    assert_eq!(token.access_token, NEW_ACCESS_TOKEN);
    assert_eq!(token.refresh_token, NEW_REFRESH_TOKEN);
    assert_eq!(token.expires_in, 7200);
    let now = chrono::Utc::now().timestamp();
    assert!(
        (token.expires_at - now).abs_diff(7200) <= 5,
        "expires_at ({}) drifted from now+7200 ({}) by more than 5s",
        token.expires_at,
        now + 7200
    );

    // Now drive via `RealGitLabApiClient::refresh_oauth_token` so the
    // install-extra plumbing is exercised end-to-end.
    let mut extra: HashMap<String, serde_json::Value> = HashMap::new();
    extra.insert(
        "oauth_client_id".to_string(),
        serde_json::Value::String(TEST_CLIENT_ID.to_string()),
    );
    extra.insert(
        "oauth_client_secret".to_string(),
        serde_json::Value::String(TEST_CLIENT_SECRET.to_string()),
    );
    extra.insert(
        "oauth_refresh_token".to_string(),
        serde_json::Value::String(TEST_REFRESH_TOKEN.to_string()),
    );
    let install = install_with(&server.uri(), extra);
    let client = RealGitLabApiClient::new().with_base_url(server.uri());
    let refreshed = client.refresh_oauth_token(&install).await.expect("real client refresh");
    assert_eq!(refreshed.access_token, NEW_ACCESS_TOKEN);
    assert_eq!(refreshed.refresh_token, NEW_REFRESH_TOKEN);

    // Missing-client-id surfaces an Invalid error (no network call).
    let mut bad_extra: HashMap<String, serde_json::Value> = HashMap::new();
    bad_extra.insert(
        "oauth_client_secret".to_string(),
        serde_json::Value::String(TEST_CLIENT_SECRET.to_string()),
    );
    bad_extra.insert(
        "oauth_refresh_token".to_string(),
        serde_json::Value::String(TEST_REFRESH_TOKEN.to_string()),
    );
    let bad_install = install_with(&server.uri(), bad_extra);
    let err = client.refresh_oauth_token(&bad_install).await.unwrap_err();
    match err {
        GitLabError::Invalid(msg) => {
            assert!(
                msg.contains("oauth_client_id"),
                "expected oauth_client_id error, got: {msg}"
            );
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn gitlab_webhook_signature_verification_modern() {
    let secret = b"super-secret-gitlab-webhook";
    let body = br#"{"object_kind":"note","object_attributes":{"id":7}}"#;
    let now: i64 = 1_754_500_000;

    // Forge a valid modern signature.
    let sig = compute_signature(secret, body, now);
    assert!(sig.starts_with("t="), "signature carries t= prefix");
    assert!(sig.contains(",v1="), "signature carries ,v1= segment");

    // Happy path.
    verify_signature(secret, body, Some(&sig), None, now).expect("happy-path verification");

    // Slight clock drift inside the replay window is accepted.
    verify_signature(secret, body, Some(&sig), None, now + 60).expect("drift inside window");

    // Replay-window: a timestamp 6 minutes in the past is rejected.
    let stale_now = now + REPLAY_WINDOW_SECS + 1;
    let err = verify_signature(secret, body, Some(&sig), None, stale_now).unwrap_err();
    assert_eq!(err, SignatureError::ReplayWindow);

    // Tamper the body — must reject (Mismatch, not ReplayWindow).
    let mut tampered = body.to_vec();
    tampered[0] ^= 0x01;
    let err = verify_signature(secret, &tampered, Some(&sig), None, now).unwrap_err();
    assert_eq!(err, SignatureError::Mismatch);

    // Wrong secret — must reject.
    let err = verify_signature(b"wrong-secret", body, Some(&sig), None, now).unwrap_err();
    assert_eq!(err, SignatureError::Mismatch);

    // Malformed (missing v1= segment).
    let err = verify_signature(secret, body, Some("t=12345,v2=abcdef"), None, now).unwrap_err();
    assert_eq!(err, SignatureError::Malformed);

    // Malformed (non-hex v1=).
    let err =
        verify_signature(secret, body, Some(&format!("t={now},v1=zzzz")), None, now).unwrap_err();
    assert_eq!(err, SignatureError::Malformed);

    // Both modern + legacy missing → NoHeader.
    let err = verify_signature(secret, body, None, None, now).unwrap_err();
    assert_eq!(err, SignatureError::NoHeader);

    // Legacy path: shared-secret compare.
    let legacy_secret = "shared-secret-legacy";
    verify_signature(
        legacy_secret.as_bytes(),
        body,
        None,
        Some(legacy_secret),
        now,
    )
    .expect("legacy happy path");

    // Legacy: wrong secret rejected.
    let err =
        verify_signature(legacy_secret.as_bytes(), body, None, Some("wrong"), now).unwrap_err();
    assert_eq!(err, SignatureError::LegacyMismatch);

    // Modern is preferred when both supplied; legacy ignored in that
    // case.  With a valid modern + a bogus legacy → still Ok.
    verify_signature(secret, body, Some(&sig), Some("bogus-legacy"), now)
        .expect("modern preferred over legacy");

    // Sanity: header constants match the canonical GitLab names.
    assert_eq!(GITLAB_SIGNATURE_HEADER, "webhook-signature");
    assert_eq!(GITLAB_LEGACY_TOKEN_HEADER, "X-Gitlab-Token");
}

#[tokio::test]
async fn gitlab_fetch_thread_with_discussions() {
    let server = MockServer::start().await;

    // Build a GraphQL response with an issue + 3 discussions:
    // - d1: 2 notes, resolved
    // - d2: 1 note, unresolved
    // - d3: 3 notes, unresolved (most recent)
    let now = chrono::Utc::now();
    let note_at = |secs_offset: i64| -> String {
        (now + chrono::Duration::seconds(secs_offset)).to_rfc3339()
    };

    let graphql_resp = serde_json::json!({
        "data": {
            "project": {
                "issue": {
                    "title": "scripted issue",
                    "description": "the body",
                    "state": "opened",
                    "webUrl": "https://gitlab.example.com/acme/demo/-/issues/42",
                    "createdAt": now.to_rfc3339(),
                    "author": { "username": "alice" },
                    "discussions": {
                        "nodes": [
                            {
                                "id": "gid://gitlab/Discussion/d1",
                                "resolved": true,
                                "notes": {
                                    "nodes": [
                                        {
                                            "id": "gid://gitlab/Note/n1",
                                            "body": "discussion 1 note 1",
                                            "author": { "username": "alice" },
                                            "createdAt": note_at(1),
                                            "resolvable": true,
                                            "resolved": true,
                                        },
                                        {
                                            "id": "gid://gitlab/Note/n2",
                                            "body": "discussion 1 note 2",
                                            "author": { "username": "bob" },
                                            "createdAt": note_at(2),
                                            "resolvable": true,
                                            "resolved": true,
                                        },
                                    ]
                                }
                            },
                            {
                                "id": "gid://gitlab/Discussion/d2",
                                "resolved": false,
                                "notes": {
                                    "nodes": [
                                        {
                                            "id": "gid://gitlab/Note/n3",
                                            "body": "discussion 2 note 1",
                                            "author": { "username": "carol" },
                                            "createdAt": note_at(3),
                                            "resolvable": true,
                                            "resolved": false,
                                        },
                                    ]
                                }
                            },
                            {
                                "id": "gid://gitlab/Discussion/d3",
                                "resolved": false,
                                "notes": {
                                    "nodes": [
                                        {
                                            "id": "gid://gitlab/Note/n4",
                                            "body": "discussion 3 note 1",
                                            "author": { "username": "alice" },
                                            "createdAt": note_at(4),
                                            "resolvable": true,
                                            "resolved": false,
                                        },
                                        {
                                            "id": "gid://gitlab/Note/n5",
                                            "body": "discussion 3 note 2",
                                            "author": { "username": "dave" },
                                            "createdAt": note_at(5),
                                            "resolvable": true,
                                            "resolved": false,
                                        },
                                        {
                                            "id": "gid://gitlab/Note/n6",
                                            "body": "discussion 3 note 3",
                                            "author": { "username": "alice" },
                                            "createdAt": note_at(6),
                                            "resolvable": true,
                                            "resolved": false,
                                        },
                                    ]
                                }
                            },
                        ]
                    }
                }
            }
        }
    });

    // Direct parser exercise (no HTTP layer).
    let thread = parse_thread_response(&graphql_resp, DEFAULT_THREAD_BUDGET).expect("parse");
    assert_eq!(thread.title, "scripted issue");
    assert_eq!(thread.body, "the body");
    assert_eq!(
        thread.comments.len(),
        6,
        "all 6 notes preserved at default budget"
    );
    // Sorted ascending by createdAt — first note from d1, last from d3.
    assert_eq!(thread.comments[0].body, "discussion 1 note 1");
    assert_eq!(thread.comments[5].body, "discussion 3 note 3");
    assert_eq!(
        thread.latest_message.as_deref(),
        Some("gid://gitlab/Note/n6"),
        "latest_message == most-recent note id"
    );
    assert_eq!(
        thread.metadata.get("state").map(String::as_str),
        Some("opened")
    );
    assert_eq!(
        thread.metadata.get("author").map(String::as_str),
        Some("alice")
    );
    let discussions_json = thread.metadata.get("discussions").expect("discussions metadata key");
    let discussions: serde_json::Value =
        serde_json::from_str(discussions_json).expect("parse discussions json");
    let arr = discussions.as_array().expect("discussions is array");
    assert_eq!(arr.len(), 3, "3 discussions preserved");
    assert_eq!(
        arr[0].get("id").and_then(|v| v.as_str()),
        Some("gid://gitlab/Discussion/d1")
    );
    assert_eq!(arr[0].get("resolved").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        arr[1].get("id").and_then(|v| v.as_str()),
        Some("gid://gitlab/Discussion/d2")
    );
    assert_eq!(
        arr[1].get("resolved").and_then(|v| v.as_bool()),
        Some(false)
    );
    let d3_note_ids = arr[2].get("note_ids").and_then(|v| v.as_array()).expect("note_ids");
    assert_eq!(d3_note_ids.len(), 3, "discussion 3 has 3 notes");

    // Truncation policy: budget=2 keeps the 2 most-recent notes
    // (n5, n6).  The earlier discussions' note_ids lists become empty.
    let truncated = parse_thread_response(&graphql_resp, 2).expect("parse with tight budget");
    assert_eq!(truncated.comments.len(), 2);
    assert_eq!(
        truncated.comments[0].platform_message_id,
        "gid://gitlab/Note/n5"
    );
    assert_eq!(
        truncated.comments[1].platform_message_id,
        "gid://gitlab/Note/n6"
    );
    let trunc_meta: serde_json::Value =
        serde_json::from_str(truncated.metadata.get("discussions").expect("discussions"))
            .expect("parse discussions json");
    let trunc_arr = trunc_meta.as_array().expect("array");
    // The first discussion's note_ids should be empty (notes dropped),
    // but the discussion entry is still present.
    let d1_note_ids = trunc_arr[0].get("note_ids").and_then(|v| v.as_array()).expect("d1 note_ids");
    assert!(d1_note_ids.is_empty(), "d1 notes dropped after truncation");
    let d3_note_ids = trunc_arr[2].get("note_ids").and_then(|v| v.as_array()).expect("d3 note_ids");
    assert_eq!(
        d3_note_ids.len(),
        2,
        "d3 retains 2 notes (n5 + n6) after truncation"
    );

    // Now drive a wiremock round-trip via `RealGitLabApiClient::fetch_issue`.
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/12345"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 12345,
            "path_with_namespace": "acme/demo",
            "default_branch": "main",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graphql_resp))
        .mount(&server)
        .await;

    let mut extra: HashMap<String, serde_json::Value> = HashMap::new();
    extra.insert(
        "group_access_token".to_string(),
        serde_json::Value::String("glpat-test-fixture".to_string()),
    );
    let install = install_with(&server.uri(), extra);
    let client = RealGitLabApiClient::new().with_base_url(server.uri());
    let thread = client.fetch_issue(&install, 12345, 42).await.expect("fetch_issue");
    assert_eq!(thread.comments.len(), 6);
    assert_eq!(thread.body, "the body");
    assert!(thread.metadata.contains_key("discussions"));

    // Sanity: DEFAULT_THREAD_BUDGET is the documented cap.
    const _: () = assert!(DEFAULT_THREAD_BUDGET >= 6);
    // Sanity: refreshed-token shape.
    let dummy_refresh = GitLabRefreshedToken {
        access_token: "at".to_string(),
        refresh_token: "rt".to_string(),
        expires_at: 0,
        expires_in: 0,
    };
    let _ = serde_json::to_string(&dummy_refresh).expect("serialize");
}

/// The modern verifier accepts a delivery up to five minutes off the
/// server clock in either direction and rejects anything further
/// (`signature.rs`: "rejects timestamps more than 5 minutes off").
#[test]
fn gitlab_modern_signature_replay_window_is_five_minutes_either_way() {
    let secret = b"super-secret-gitlab-webhook";
    let body = br#"{"object_kind":"note","object_attributes":{"id":8}}"#;
    let ts: i64 = 1_754_500_000;
    let sig = compute_signature(secret, body, ts);

    for now in [ts + 299, ts + 300, ts - 299, ts - 300] {
        verify_signature(secret, body, Some(&sig), None, now)
            .unwrap_or_else(|e| panic!("{}s of drift is inside the window: {e}", now - ts));
    }
    for now in [ts + 301, ts - 301] {
        assert_eq!(
            verify_signature(secret, body, Some(&sig), None, now),
            Err(SignatureError::ReplayWindow),
            "{}s of drift is outside the window",
            now - ts
        );
    }
}

/// The legacy `X-Gitlab-Token` check compares every byte: a token of the
/// secret's length that differs in one byte is rejected, wherever the
/// difference is.
#[test]
fn gitlab_legacy_token_rejects_a_same_length_token() {
    let secret = "shared-secret-legacy";
    let body = br#"{"object_kind":"note"}"#;
    let now: i64 = 1_754_500_000;
    for wrong in [
        "Shared-secret-legacy",
        "shared-secret_legacy",
        "shared-secret-legacx",
    ] {
        assert_eq!(wrong.len(), secret.len());
        assert_eq!(
            verify_signature(secret.as_bytes(), body, None, Some(wrong), now),
            Err(SignatureError::LegacyMismatch),
            "{wrong:?} must not match the configured secret"
        );
    }
}
