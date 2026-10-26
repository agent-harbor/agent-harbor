// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic tests for the Codex OAuth refresh (CXR M2).
//!
//! Mock justification (per the mock policy): the token endpoint is an external
//! provider, so the tests stand up a loopback HTTP server (`wiremock`) and point
//! `TokenEndpoint` at it. That is the same override the Codex CLI honours. The
//! custody store is real: a real directory, real file locks and real sealing.
//! The JWTs are unsigned because the module reads claims without verifying
//! signatures (see codex_oauth module docs), so a test signer would add nothing.

use ah_credentials::KdfParams;
use ah_credentials::codex_account::{
    CodexAccountRecord, CodexAccountState, CodexRecordError, CodexRecordStore, CodexTokens,
    PassphraseSeal, PendingOutcome, RECORD_SCHEMA,
};
use ah_credentials::codex_oauth::{
    CodexOAuthError, RejectionReason, TokenEndpoint, build_http_client, classify_rejection,
    parse_id_claims,
};
use ah_credentials::codex_refresh::{
    CodexRefreshError, RefreshOutcome, RefreshPolicy, refresh_account,
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "high-mem-server";
const ACCOUNT: &str = "codex-work";
const ACCOUNT_ID: &str = "acct-123";
const CLIENT_ID: &str = "app_test_client";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 26, 12, 0, 0).unwrap()
}

fn jwt(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

fn id_token(account: &str, plan: &str) -> String {
    jwt(json!({
        "email": "op@example.com",
        "exp": now().timestamp() + 3600,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account,
            "chatgpt_plan_type": plan,
        }
    }))
}

fn access_token() -> String {
    jwt(json!({ "exp": now().timestamp() + 3600 }))
}

fn fast_kdf() -> KdfParams {
    KdfParams {
        salt: vec![9u8; 16],
        memory_kib: 8,
        iterations: 1,
        parallelism: 1,
    }
}

fn store(dir: &std::path::Path, host: &str) -> CodexRecordStore {
    CodexRecordStore::open_files(
        dir,
        PassphraseSeal::new("test-passphrase", Some(fast_kdf())),
        host,
    )
    .unwrap()
}

/// A record whose access token has already expired, so a refresh is due.
fn expired_record(refresher: &str) -> CodexAccountRecord {
    CodexAccountRecord {
        schema: RECORD_SCHEMA.into(),
        account: ACCOUNT.into(),
        account_id: ACCOUNT_ID.into(),
        plan: Some("plus".into()),
        entitlement_checked_at: None,
        generation: 0,
        last_refresh: now() - Duration::hours(2),
        access_expires_at: Some(now() - Duration::hours(1)),
        tokens: CodexTokens {
            id_token: id_token(ACCOUNT_ID, "plus"),
            access_token: "old-access".into(),
            refresh_token: "rt-1".into(),
        },
        state: CodexAccountState::Healthy,
        refresh_family: "family-1".into(),
        authorised_refresher: refresher.into(),
    }
}

fn endpoint(server: &MockServer) -> TokenEndpoint {
    TokenEndpoint::new(&format!("{}/oauth/token", server.uri()), CLIENT_ID).unwrap()
}

fn grant_body(refresh_token: &str) -> Value {
    json!({
        "grant_type": "refresh_token",
        "client_id": CLIENT_ID,
        "refresh_token": refresh_token,
    })
}

async fn mock_grant(
    server: &MockServer,
    refresh_token: &str,
    response: ResponseTemplate,
    times: u64,
) {
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_json(grant_body(refresh_token)))
        .respond_with(response)
        .expect(times)
        .mount(server)
        .await;
}

fn ok_body(plan: &str, rotated: Option<&str>) -> Value {
    let mut body = json!({
        "access_token": access_token(),
        "token_type": "bearer",
        "id_token": id_token(ACCOUNT_ID, plan),
        "expires_in": 3600,
    });
    if let Some(rt) = rotated {
        body["refresh_token"] = json!(rt);
    }
    body
}

async fn run(
    store: &CodexRecordStore,
    server: &MockServer,
    force: bool,
) -> Result<RefreshOutcome, CodexRefreshError> {
    refresh_account(
        store,
        &build_http_client().unwrap(),
        &endpoint(server),
        ACCOUNT,
        now(),
        RefreshPolicy::default(),
        force,
    )
    .await
}

#[tokio::test]
async fn refresh_rotates_tokens_and_updates_plan() {
    let server = MockServer::start().await;
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(200).set_body_json(ok_body("pro", Some("rt-2"))),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(expired_record(HOST)).unwrap();

    let outcome = run(&s, &server, false).await.unwrap();
    assert_eq!(outcome, RefreshOutcome::Refreshed { generation: 2 });

    let rec = s.load(ACCOUNT).unwrap().unwrap();
    assert_eq!(
        rec.tokens.refresh_token, "rt-2",
        "rotated token must be stored"
    );
    assert_eq!(
        rec.plan.as_deref(),
        Some("pro"),
        "entitlement follows the id_token"
    );
    assert_eq!(rec.entitlement_checked_at, Some(now()));
    assert_eq!(rec.last_refresh, now());
    assert_eq!(rec.access_expires_at, Some(now() + Duration::seconds(3600)));
    assert_eq!(rec.state, CodexAccountState::Healthy);
}

#[tokio::test]
async fn fresh_access_token_sends_nothing() {
    let server = MockServer::start().await;
    mock_grant(&server, "rt-1", ResponseTemplate::new(200), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    let mut rec = expired_record(HOST);
    rec.access_expires_at = Some(now() + Duration::hours(2));
    rec.last_refresh = now();
    s.create(rec).unwrap();

    let outcome = run(&s, &server, false).await.unwrap();
    assert_eq!(outcome, RefreshOutcome::Fresh { generation: 1 });
}

#[tokio::test]
async fn second_refresh_after_success_is_a_no_op() {
    let server = MockServer::start().await;
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(200).set_body_json(ok_body("plus", Some("rt-2"))),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(expired_record(HOST)).unwrap();

    run(&s, &server, false).await.unwrap();
    let again = run(&s, &server, false).await.unwrap();
    assert_eq!(again, RefreshOutcome::Fresh { generation: 2 });
}

#[tokio::test]
async fn forced_refresh_runs_even_when_fresh() {
    let server = MockServer::start().await;
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(200).set_body_json(ok_body("plus", Some("rt-2"))),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    let mut rec = expired_record(HOST);
    rec.access_expires_at = Some(now() + Duration::hours(2));
    rec.last_refresh = now();
    s.create(rec).unwrap();

    let outcome = run(&s, &server, true).await.unwrap();
    assert_eq!(outcome, RefreshOutcome::Refreshed { generation: 2 });
}

#[tokio::test]
async fn rejected_refresh_token_needs_reauth_and_is_never_replayed() {
    let server = MockServer::start().await;
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(400).set_body_json(json!({ "error": "invalid_grant" })),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(expired_record(HOST)).unwrap();

    assert_eq!(
        run(&s, &server, false).await.unwrap(),
        RefreshOutcome::NeedsReauth { generation: 2 }
    );
    // The dead token is never sent again, even when forced.
    assert_eq!(
        run(&s, &server, true).await.unwrap(),
        RefreshOutcome::NeedsReauth { generation: 2 }
    );
    assert_eq!(
        s.load(ACCOUNT).unwrap().unwrap().tokens.refresh_token,
        "rt-1"
    );
}

#[tokio::test]
async fn reused_refresh_token_marks_family_suspect_and_stops() {
    let server = MockServer::start().await;
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(400).set_body_json(json!({
            "error": { "code": "refresh_token_reused" }
        })),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(expired_record(HOST)).unwrap();

    assert_eq!(
        run(&s, &server, false).await.unwrap(),
        RefreshOutcome::Suspect { generation: 2 }
    );
    assert_eq!(
        run(&s, &server, true).await.unwrap(),
        RefreshOutcome::Suspect { generation: 2 }
    );
    assert_eq!(
        s.load(ACCOUNT).unwrap().unwrap().state,
        CodexAccountState::Suspect
    );
}

#[tokio::test]
async fn transient_server_failure_changes_nothing() {
    let server = MockServer::start().await;
    mock_grant(&server, "rt-1", ResponseTemplate::new(503), 1).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    let before = s.create(expired_record(HOST)).unwrap();

    let err = run(&s, &server, false).await.unwrap_err();
    assert!(matches!(
        err,
        CodexRefreshError::Transient(CodexOAuthError::Unavailable(503))
    ));
    assert_eq!(s.load(ACCOUNT).unwrap().unwrap(), before);
}

#[tokio::test]
async fn response_without_rotation_marks_suspect_and_keeps_old_refresh_token() {
    let server = MockServer::start().await;
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(200).set_body_json(ok_body("plus", None)),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    s.create(expired_record(HOST)).unwrap();

    assert_eq!(
        run(&s, &server, false).await.unwrap(),
        RefreshOutcome::Suspect { generation: 2 }
    );
    let rec = s.load(ACCOUNT).unwrap().unwrap();
    assert_eq!(rec.tokens.refresh_token, "rt-1");
    assert_ne!(
        rec.tokens.access_token, "old-access",
        "the validated access token is still committed"
    );
}

#[tokio::test]
async fn account_mismatch_is_refused_and_family_suspect() {
    let server = MockServer::start().await;
    let mut body = ok_body("plus", Some("rt-2"));
    body["id_token"] = json!(id_token("acct-someone-else", "plus"));
    mock_grant(
        &server,
        "rt-1",
        ResponseTemplate::new(200).set_body_json(body),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    let before = s.create(expired_record(HOST)).unwrap();

    let err = run(&s, &server, false).await.unwrap_err();
    assert!(matches!(
        err,
        CodexRefreshError::OAuth(CodexOAuthError::AccountMismatch { .. })
    ));
    let rec = s.load(ACCOUNT).unwrap().unwrap();
    assert_eq!(rec.state, CodexAccountState::Suspect);
    assert_eq!(rec.account_id, before.account_id);
    assert_eq!(
        rec.tokens.access_token, "old-access",
        "no token from a refused response"
    );
    assert_eq!(rec.tokens.refresh_token, "rt-1");
}

#[tokio::test]
async fn replica_host_cannot_refresh_and_sends_nothing() {
    let server = MockServer::start().await;
    mock_grant(&server, "rt-1", ResponseTemplate::new(200), 0).await;
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), HOST).create(expired_record(HOST)).unwrap();

    let replica = store(dir.path(), "laptop");
    let err = run(&replica, &server, false).await.unwrap_err();
    assert!(matches!(
        err,
        CodexRefreshError::Store(CodexRecordError::NotAuthorisedRefresher { .. })
    ));
}

#[tokio::test]
async fn pending_record_from_a_crash_is_applied_before_anything_else() {
    let server = MockServer::start().await;
    mock_grant(&server, "rt-1", ResponseTemplate::new(200), 0).await;
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path(), HOST);
    let mut rec = expired_record(HOST);
    rec.access_expires_at = Some(now() + Duration::hours(2));
    rec.last_refresh = now();
    s.create(rec.clone()).unwrap();
    // Simulate a rotation that was staged, then the process died before commit.
    let mut staged = rec.clone();
    staged.tokens.refresh_token = "rt-2".into();
    s.stage_pending(ACCOUNT, 1, staged).unwrap();

    let outcome = run(&s, &server, false).await.unwrap();
    assert_eq!(outcome, RefreshOutcome::RecoveredPending { generation: 2 });
    assert_eq!(
        s.load(ACCOUNT).unwrap().unwrap().tokens.refresh_token,
        "rt-2"
    );
    assert_eq!(s.recover_pending(ACCOUNT).unwrap(), PendingOutcome::None);
}

#[test]
fn endpoint_refuses_plain_http_off_loopback() {
    assert!(TokenEndpoint::new("http://auth.openai.com/oauth/token", CLIENT_ID).is_err());
    assert!(TokenEndpoint::new("https://auth.openai.com/oauth/token", CLIENT_ID).is_ok());
    assert!(TokenEndpoint::new("http://127.0.0.1:9/oauth/token", CLIENT_ID).is_ok());
    assert!(TokenEndpoint::new("https://auth.openai.com/oauth/token", "  ").is_err());
}

#[test]
fn rejection_classes_map_to_the_spec_taxonomy() {
    assert_eq!(
        classify_rejection(400, br#"{"error":"refresh_token_expired"}"#),
        CodexOAuthError::Rejected(RejectionReason::Expired)
    );
    assert_eq!(
        classify_rejection(400, br#"{"error":{"code":"refresh_token_invalidated"}}"#),
        CodexOAuthError::Rejected(RejectionReason::Invalidated)
    );
    assert_eq!(
        classify_rejection(400, br#"{"error":"invalid_grant"}"#),
        CodexOAuthError::Rejected(RejectionReason::InvalidGrant)
    );
    assert_eq!(
        classify_rejection(401, b"not json"),
        CodexOAuthError::Rejected(RejectionReason::Unauthorized)
    );
    assert_eq!(
        classify_rejection(429, b""),
        CodexOAuthError::Unavailable(429)
    );
    assert_eq!(
        classify_rejection(400, br#"{"error":"refresh_token_reused"}"#),
        CodexOAuthError::Reused
    );
}

#[test]
fn id_claims_are_read_from_the_namespaced_payload() {
    let claims = parse_id_claims(&id_token("acct-9", "business")).unwrap();
    assert_eq!(claims.account_id.as_deref(), Some("acct-9"));
    assert_eq!(claims.plan.as_deref(), Some("business"));
    assert_eq!(claims.email.as_deref(), Some("op@example.com"));
    assert!(claims.expires_at.is_some());
}

#[test]
fn adoption_from_auth_json_builds_a_record_owned_by_this_host() {
    use ah_credentials::codex_oauth::{apply_to_auth_json, record_from_auth_json};
    let auth = json!({
        "tokens": {
            "id_token": id_token(ACCOUNT_ID, "pro"),
            "access_token": access_token(),
            "refresh_token": "rt-adopt",
            "account_id": ACCOUNT_ID,
        },
        "last_refresh": "2026-10-25T09:00:00Z",
    });
    let rec = record_from_auth_json(ACCOUNT, &auth, HOST, "fam-a", now()).unwrap();
    assert_eq!(rec.plan.as_deref(), Some("pro"));
    assert_eq!(rec.authorised_refresher, HOST);
    assert_eq!(rec.tokens.refresh_token, "rt-adopt");

    let mut written = json!({ "auth_mode": "chatgpt", "tokens": {} });
    apply_to_auth_json(&mut written, &rec);
    assert_eq!(written["auth_mode"], "chatgpt", "unrelated fields survive");
    assert_eq!(written["tokens"]["refresh_token"], "rt-adopt");
}
