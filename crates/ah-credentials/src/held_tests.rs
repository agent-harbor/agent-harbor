// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of held-login refreshes: login shapes, the write-ahead journal
//! state machine, failure classification, and the single-flight.
//!
//! # Mocks
//!
//! - **Token endpoint** (`wiremock`, plaintext loopback HTTP, reached through
//!   [`RefreshEndpoints::with_override`]). Justification: the real token
//!   endpoints cannot be driven to a given answer (reuse, `5xx`, a slow
//!   answer) on demand, and a test must never present a token to a real
//!   provider. Every token here is a fake test value.
//! - **Credential store**: a real registry in a temporary directory.

use super::*;
use crate::test_utils::TestLog;
use crate::types::HolderRecord;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::matchers::{body_json, body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const DEVICE: &str = "0123456789abcdef0123456789abcdef";
const OLD_REFRESH: &str = "fake-refresh-token-generation-0";
const NEW_REFRESH: &str = "fake-refresh-token-generation-1";
const NEW_ACCESS_MARKER: &str = "fake-access-generation-1";

/// An unsigned JWT-shaped token whose payload carries `exp` and a marker.
fn jwt(exp: DateTime<Utc>, marker: &str) -> String {
    let encode = |value: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string().as_bytes())
    };
    format!(
        "{}.{}.sig",
        encode(json!({ "alg": "none" })),
        encode(json!({ "exp": exp.timestamp(), "marker": marker }))
    )
}

fn codex_login(access_exp: DateTime<Utc>, refresh: &str) -> Value {
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": jwt(access_exp, "id-0"),
            "access_token": jwt(access_exp, "access-0"),
            "refresh_token": refresh,
            "account_id": "fake-chatgpt-account",
        },
        "last_refresh": "2026-01-01T00:00:00Z",
    })
}

fn grok_login(expires_at: DateTime<Utc>, refresh: &str) -> Value {
    json!({
        "https://auth.x.ai::fake-client": {
            "auth_mode": "oidc",
            "key": "fake-grok-access-0",
            "refresh_token": refresh,
            "expires_at": expires_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "oidc_issuer": "https://auth.x.ai",
            "oidc_client_id": "fake-client",
        }
    })
}

/// A temporary registry holding one held account.
struct Store {
    _dir: tempfile::TempDir,
    config: CredentialsConfig,
    account: Account,
}

impl Store {
    async fn new(agent: AgentSoftware, payload: &Value) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            storage_path: Some(dir.path().join("credentials")),
            ..Default::default()
        };
        let mut account = Account::new("held-account".to_string(), agent);
        account.holder = Some(HolderRecord::new(DEVICE, sha256_hex(OLD_REFRESH)));
        let mut registry = crate::types::AccountRegistry::new();
        registry.add_account(account.clone());
        save_registry(&config, &registry).await.expect("save registry");
        crate::storage::write_account_credentials(&config, &account, payload, None, None)
            .await
            .expect("write login");
        Self {
            _dir: dir,
            config,
            account,
        }
    }

    async fn stored(&self) -> Value {
        read_account_credentials(&self.config, &self.account, None)
            .await
            .expect("read login")
    }

    async fn entry(&self) -> Account {
        load_registry(&self.config)
            .await
            .expect("registry")
            .accounts
            .into_iter()
            .find(|account| account.name == self.account.name)
            .expect("entry")
    }

    async fn journal(&self) -> Option<RefreshJournal> {
        read_journal(&self.config, &self.account).await.expect("journal")
    }
}

fn endpoints(server: &MockServer) -> RefreshEndpoints {
    RefreshEndpoints::new(None)
        .expect("endpoints")
        .with_override("auth.openai.com", &server.uri())
        .expect("codex override")
        .with_override("auth.x.ai", &server.uri())
        .expect("grok override")
        .with_exchange_timeout(Duration::from_secs(2))
}

fn codex_answer() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id_token": jwt(Utc::now() + chrono::Duration::hours(1), "id-1"),
        "access_token": jwt(Utc::now() + chrono::Duration::hours(1), NEW_ACCESS_MARKER),
        "refresh_token": NEW_REFRESH,
    }))
}

fn due() -> DateTime<Utc> {
    Utc::now() + chrono::Duration::minutes(1)
}

fn fresh() -> DateTime<Utc> {
    Utc::now() + chrono::Duration::hours(1)
}

#[test]
fn shapes_cover_the_held_logins_only() {
    assert_eq!(
        HeldLoginShape::of(AgentSoftware::Codex, &codex_login(fresh(), OLD_REFRESH)),
        Some(HeldLoginShape::CodexChatgpt)
    );
    // An API-key Codex account is not a held login.
    assert_eq!(
        HeldLoginShape::of(
            AgentSoftware::Codex,
            &json!({ "OPENAI_API_KEY": "sk-fake" })
        ),
        None
    );
    assert_eq!(
        HeldLoginShape::of(AgentSoftware::Grok, &grok_login(fresh(), OLD_REFRESH)),
        Some(HeldLoginShape::GrokOidc {
            entry: "https://auth.x.ai::fake-client".into(),
            client_id: "fake-client".into(),
        })
    );
    // Another issuer, or two refreshable entries, is not held.
    let other_issuer = json!({ "https://idp.example::c": { "key": "k", "refresh_token": "r" } });
    assert_eq!(HeldLoginShape::of(AgentSoftware::Grok, &other_issuer), None);
    let two = json!({
        "https://auth.x.ai::a": { "key": "k", "refresh_token": "r" },
        "https://auth.x.ai::b": { "key": "k", "refresh_token": "r" },
    });
    assert_eq!(HeldLoginShape::of(AgentSoftware::Grok, &two), None);
    // Claude Code's claude.ai login is held since G2 (Q40); without recorded
    // scopes its refresh asks for Claude Code's default set.
    let claude = json!({ "claudeAiOauth": { "accessToken": "a", "refreshToken": "r" } });
    assert_eq!(
        HeldLoginShape::of(AgentSoftware::Claude, &claude),
        Some(HeldLoginShape::ClaudeAiOauth {
            scope: crate::claude::CLAUDE_OAUTH_SCOPES.to_string(),
        })
    );
    // Other agents' logins are not held.
    assert_eq!(HeldLoginShape::of(AgentSoftware::Gemini, &claude), None);
}

#[test]
fn refresh_windows_follow_the_agents() {
    let now = Utc::now();
    let codex = HeldLoginShape::CodexChatgpt;
    assert!(!codex.refresh_due(&codex_login(now + chrono::Duration::minutes(6), "r"), now));
    assert!(codex.refresh_due(&codex_login(now + chrono::Duration::minutes(4), "r"), now));
    // No parseable `exp`: `last_refresh` older than eight days.
    let mut opaque = codex_login(now, "r");
    opaque["tokens"]["access_token"] = json!("opaque");
    opaque["last_refresh"] = json!((now - chrono::Duration::days(7)).to_rfc3339());
    assert!(!codex.refresh_due(&opaque, now));
    opaque["last_refresh"] = json!((now - chrono::Duration::days(9)).to_rfc3339());
    assert!(codex.refresh_due(&opaque, now));

    let grok = HeldLoginShape::of(AgentSoftware::Grok, &grok_login(now, "r")).expect("grok");
    assert!(!grok.refresh_due(&grok_login(now + chrono::Duration::seconds(310), "r"), now));
    assert!(grok.refresh_due(&grok_login(now + chrono::Duration::seconds(290), "r"), now));
}

#[test]
fn merge_stores_what_the_agents_store() {
    let now = Utc::now();
    let stored = codex_login(now, OLD_REFRESH);
    let merged = HeldLoginShape::CodexChatgpt.merge(
        &stored,
        &TokenResponse {
            access_token: Some("new-access".into()),
            refresh_token: Some(NEW_REFRESH.into()),
            ..Default::default()
        },
        now,
    );
    assert_eq!(merged["tokens"]["access_token"], "new-access");
    assert_eq!(merged["tokens"]["refresh_token"], NEW_REFRESH);
    // Omitted fields are kept (Codex keeps its id token when none is returned).
    assert_eq!(merged["tokens"]["id_token"], stored["tokens"]["id_token"]);
    assert_eq!(merged["tokens"]["account_id"], "fake-chatgpt-account");
    assert_ne!(merged["last_refresh"], stored["last_refresh"]);

    let grok_stored = grok_login(now, OLD_REFRESH);
    let shape = HeldLoginShape::of(AgentSoftware::Grok, &grok_stored).expect("grok");
    let merged = shape.merge(
        &grok_stored,
        &TokenResponse {
            access_token: Some("new-grok-access".into()),
            refresh_token: Some(NEW_REFRESH.into()),
            expires_in: Some(600),
            ..Default::default()
        },
        now,
    );
    let entry = &merged["https://auth.x.ai::fake-client"];
    assert_eq!(entry["key"], "new-grok-access");
    assert_eq!(entry["refresh_token"], NEW_REFRESH);
    assert_eq!(
        entry["expires_at"],
        (now + chrono::Duration::seconds(600)).to_rfc3339_opts(SecondsFormat::Millis, true)
    );
    assert_eq!(entry["oidc_client_id"], "fake-client");
}

#[test]
fn rejections_are_classified_as_codex_classifies_them() {
    let body = |value: Value| value.to_string().into_bytes();
    assert!(matches!(
        classify_rejection(
            401,
            &body(json!({ "error": { "code": "refresh_token_reused" } }))
        ),
        ExchangeError::Reuse
    ));
    assert!(matches!(
        classify_rejection(400, &body(json!({ "error": "refresh_token_expired" }))),
        ExchangeError::Permanent(code) if code == "refresh_token_expired"
    ));
    assert!(matches!(
        classify_rejection(400, &body(json!({ "error": "invalid_grant" }))),
        ExchangeError::Permanent(code) if code == "invalid_grant"
    ));
    assert!(matches!(
        classify_rejection(401, b"{}"),
        ExchangeError::Permanent(_)
    ));
    assert!(matches!(
        classify_rejection(500, b"oops"),
        ExchangeError::AfterSend(_)
    ));
    assert!(matches!(
        classify_rejection(400, &body(json!({ "error": "invalid_request" }))),
        ExchangeError::AfterSend(_)
    ));
    // A provider code that is not a short identifier is never echoed.
    match classify_rejection(429, &body(json!({ "error": "x".repeat(200) }))) {
        ExchangeError::AfterSend(reason) => assert!(!reason.contains("xxxx"), "{reason}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn journal_serialises_with_a_state_tag_and_redacts_tokens_in_debug() {
    let sent = RefreshJournal::Sent {
        started_at: DateTime::from_timestamp(1_700_000_000, 0).expect("time"),
        presented_refresh_token_sha256: sha256_hex(OLD_REFRESH),
    };
    let value = serde_json::to_value(&sent).expect("serialise");
    assert_eq!(value["state"], "sent");
    assert_eq!(
        value["presented_refresh_token_sha256"],
        sha256_hex(OLD_REFRESH)
    );
    assert_eq!(
        serde_json::from_value::<RefreshJournal>(value).expect("parse"),
        sent
    );
    let received = RefreshJournal::Received {
        received_at: Utc::now(),
        presented_refresh_token_sha256: String::new(),
        response: TokenResponse {
            access_token: Some("secret-access".into()),
            refresh_token: Some("secret-refresh".into()),
            ..Default::default()
        },
    };
    let value = serde_json::to_value(&received).expect("serialise");
    assert_eq!(value["state"], "received");
    assert_eq!(value["response"]["refresh_token"], "secret-refresh");
    let debug = format!("{received:?}");
    assert!(!debug.contains("secret"), "{debug}");
}

#[tokio::test]
async fn due_codex_login_is_refreshed_and_committed_through_the_journal() {
    let log = TestLog::new("held_codex_commit");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_json(json!({
            "client_id": CODEX_CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": OLD_REFRESH,
        })))
        .respond_with(codex_answer())
        .expect(1)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("refresh");
    log.append(format!("outcome {:?}", report.outcome));
    assert_eq!(report.outcome, RefreshOutcome::Committed);
    let stored = store.stored().await;
    assert_eq!(stored["tokens"]["refresh_token"], NEW_REFRESH);
    assert!(
        stored["tokens"]["access_token"]
            .as_str()
            .and_then(jwt_exp)
            .is_some_and(|exp| exp > Utc::now() + chrono::Duration::minutes(30))
    );
    assert_eq!(stored["tokens"]["account_id"], "fake-chatgpt-account");
    assert_eq!(
        store.journal().await,
        None,
        "the journal is removed on commit"
    );
    let entry = store.entry().await;
    let holder = entry.holder.expect("holder");
    assert!(holder.last_refresh.is_some());
    assert!(holder.last_refresh_error.is_empty());
    assert_eq!(entry.status, AccountStatus::Active);
}

#[tokio::test]
async fn not_due_and_superseded_logins_are_not_refreshed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(codex_answer())
        .expect(0)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(fresh(), OLD_REFRESH)).await;
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("not due");
    assert_eq!(report.outcome, RefreshOutcome::NotDue);

    // Due, but another process already replaced the token the caller meant
    // to present: its result is adopted, nothing is sent.
    let due_store = Store::new(AgentSoftware::Codex, &codex_login(due(), NEW_REFRESH)).await;
    let report = refresh_held_login(
        &due_store.config,
        &due_store.account,
        &endpoints(&server),
        &RefreshRequest {
            expected_refresh_token_sha256: Some(sha256_hex(OLD_REFRESH)),
            force: true,
        },
    )
    .await
    .expect("adopted");
    assert_eq!(report.outcome, RefreshOutcome::Adopted);
    assert_eq!(report.payload["tokens"]["refresh_token"], NEW_REFRESH);
}

#[tokio::test]
async fn received_journal_is_committed_on_recovery_without_a_provider_call() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(codex_answer())
        .expect(0)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    write_journal(
        &store.config,
        &store.account,
        &RefreshJournal::Received {
            received_at: Utc::now(),
            presented_refresh_token_sha256: String::new(),
            response: TokenResponse {
                access_token: Some(jwt(fresh(), NEW_ACCESS_MARKER)),
                refresh_token: Some(NEW_REFRESH.into()),
                ..Default::default()
            },
        },
    )
    .await
    .expect("journal");
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("recovered");
    assert_eq!(report.outcome, RefreshOutcome::Recovered);
    assert_eq!(store.stored().await["tokens"]["refresh_token"], NEW_REFRESH);
    assert_eq!(store.journal().await, None);
}

#[tokio::test]
async fn interrupted_sent_journal_is_retried_once_and_a_rejection_is_needs_login() {
    let server = MockServer::start().await;
    // The lost grant had been processed: the stored token is now a retired
    // one and the provider answers reuse.
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": { "code": "refresh_token_reused", "message": "reused" }
        })))
        .expect(1)
        .mount(&server)
        .await;
    // Not due: an interrupted refresh is retried even so.
    let store = Store::new(AgentSoftware::Codex, &codex_login(fresh(), OLD_REFRESH)).await;
    write_journal(
        &store.config,
        &store.account,
        &RefreshJournal::Sent {
            started_at: Utc::now(),
            presented_refresh_token_sha256: sha256_hex(OLD_REFRESH),
        },
    )
    .await
    .expect("journal");
    let failure = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect_err("rejected");
    assert_eq!(
        failure,
        HeldFailure::NeedsLogin {
            reason: INTERRUPTED_REFRESH.into()
        },
        "a rejected retry of an interrupted refresh is needs_login, not reuse"
    );
    let entry = store.entry().await;
    assert_eq!(entry.status, AccountStatus::Expired);
    let holder = entry.holder.expect("holder");
    assert_eq!(holder.last_refresh_error, NEEDS_LOGIN);
    assert_eq!(holder.last_refresh_error_reason, INTERRUPTED_REFRESH);
    assert_eq!(store.journal().await, None);
    assert_eq!(HeldFailure::recorded(&store.entry().await), Some(failure));
}

#[tokio::test]
async fn superseded_sent_journal_is_removed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(codex_answer())
        .expect(0)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(fresh(), NEW_REFRESH)).await;
    write_journal(
        &store.config,
        &store.account,
        &RefreshJournal::Sent {
            started_at: Utc::now(),
            presented_refresh_token_sha256: sha256_hex(OLD_REFRESH),
        },
    )
    .await
    .expect("journal");
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("not due");
    assert_eq!(report.outcome, RefreshOutcome::NotDue);
    assert_eq!(store.journal().await, None);
}

#[tokio::test]
async fn transient_failure_after_send_keeps_the_sent_journal() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let failure = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect_err("transient");
    assert_eq!(failure.code(), REFRESH_UNAVAILABLE);
    assert_eq!(
        store.journal().await,
        Some(RefreshJournal::Sent {
            started_at: match store.journal().await {
                Some(RefreshJournal::Sent { started_at, .. }) => started_at,
                other => panic!("expected sent, got {other:?}"),
            },
            presented_refresh_token_sha256: sha256_hex(OLD_REFRESH),
        })
    );
    // The account stays active; the transient state is recorded.
    let entry = store.entry().await;
    assert_eq!(entry.status, AccountStatus::Active);
    assert_eq!(
        entry.holder.expect("holder").last_refresh_error,
        REFRESH_UNAVAILABLE
    );
    assert_eq!(store.stored().await["tokens"]["refresh_token"], OLD_REFRESH);
}

#[tokio::test]
async fn failure_before_delivery_removes_the_journal() {
    // A port nothing listens on: the connect fails before the grant is sent.
    let unused = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = unused.local_addr().expect("addr").port();
    drop(unused);
    let endpoints = RefreshEndpoints::new(None)
        .expect("endpoints")
        .with_override("auth.openai.com", &format!("http://127.0.0.1:{port}"))
        .expect("override");
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let failure = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints,
        &RefreshRequest::default(),
    )
    .await
    .expect_err("unreachable");
    assert_eq!(failure.code(), REFRESH_UNAVAILABLE);
    assert_eq!(store.journal().await, None);
}

#[tokio::test]
async fn permanent_rejections_are_recorded_and_classified() {
    for (status, body, expected) in [
        (
            400,
            json!({ "error": "invalid_grant" }),
            HeldFailure::NeedsLogin {
                reason: "invalid_grant".into(),
            },
        ),
        (
            401,
            json!({ "error": { "code": "refresh_token_reused" } }),
            HeldFailure::ReuseDetected,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
        let failure = refresh_held_login(
            &store.config,
            &store.account,
            &endpoints(&server),
            &RefreshRequest::default(),
        )
        .await
        .expect_err("rejected");
        assert_eq!(failure, expected);
        let entry = store.entry().await;
        assert_eq!(entry.status, AccountStatus::Expired);
        assert_eq!(
            entry.holder.as_ref().expect("holder").last_refresh_error,
            expected.code()
        );
        assert_eq!(HeldFailure::recorded(&entry), Some(expected));
        assert_eq!(store.journal().await, None);
        // The message names the fix and never a token.
        let message = failure.message(AgentSoftware::Codex, "held-account");
        assert!(
            message.contains("ah credentials reauth held-account"),
            "{message}"
        );
        assert!(!message.contains(OLD_REFRESH));
    }
}

#[tokio::test]
async fn grok_refresh_discovers_the_token_endpoint_and_sends_a_form_grant() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": "https://auth.x.ai",
            // Another host is followed when it is https; an override
            // redirects it like any other.
            "token_endpoint": "https://auth.x.ai/oauth2/token",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!("refresh_token={OLD_REFRESH}")))
        .and(body_string_contains("client_id=fake-client"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "fake-grok-access-1",
            "refresh_token": NEW_REFRESH,
            "expires_in": 3600,
            "token_type": "Bearer",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let store = Store::new(
        AgentSoftware::Grok,
        &grok_login(Utc::now() + chrono::Duration::seconds(30), OLD_REFRESH),
    )
    .await;
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("refresh");
    assert_eq!(report.outcome, RefreshOutcome::Committed);
    let entry = &store.stored().await["https://auth.x.ai::fake-client"];
    assert_eq!(entry["key"], "fake-grok-access-1");
    assert_eq!(entry["refresh_token"], NEW_REFRESH);
    let expires = DateTime::parse_from_rfc3339(entry["expires_at"].as_str().expect("expires_at"))
        .expect("rfc3339");
    assert!(expires > Utc::now() + chrono::Duration::minutes(55));
}

/// Answers a Codex grant after a delay and counts grants.
struct SlowCodexAnswer {
    grants: Arc<AtomicUsize>,
}

impl Respond for SlowCodexAnswer {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.grants.fetch_add(1, Ordering::SeqCst);
        codex_answer().set_delay(Duration::from_millis(300))
    }
}

#[tokio::test]
async fn concurrent_requests_share_one_refresh() {
    let log = TestLog::new("held_single_flight");
    let server = MockServer::start().await;
    let grants = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .respond_with(SlowCodexAnswer {
            grants: grants.clone(),
        })
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let logins = Arc::new(HeldLogins::new(endpoints(&server)));
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let logins = logins.clone();
        let config = store.config.clone();
        let account = store.account.clone();
        tasks.push(tokio::spawn(async move {
            logins.current(&config, &account).await
        }));
    }
    let mut generations = std::collections::BTreeSet::new();
    for task in tasks {
        let snapshot = task.await.expect("join").expect("current");
        assert_eq!(snapshot.payload["tokens"]["refresh_token"], NEW_REFRESH);
        generations.insert(snapshot.generation);
    }
    log.append(format!("grants {}", grants.load(Ordering::SeqCst)));
    assert_eq!(
        grants.load(Ordering::SeqCst),
        1,
        "one refresh for 16 requests"
    );
    assert_eq!(generations.len(), 1);

    // A 401 answered to an older generation needs no refresh; one answered
    // to the current generation forces one.
    let current = *generations.iter().next().expect("generation");
    logins.upstream_rejected(&store.config, &store.account, current - 1).await;
    assert_eq!(grants.load(Ordering::SeqCst), 1);
    server.reset().await;
    Mock::given(method("POST"))
        .and(body_json(json!({
            "client_id": CODEX_CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": NEW_REFRESH,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": jwt(fresh(), "access-2"),
            "refresh_token": "fake-refresh-token-generation-2",
        })))
        .expect(1)
        .mount(&server)
        .await;
    logins.upstream_rejected(&store.config, &store.account, current).await;
    let snapshot = logins.current(&store.config, &store.account).await.expect("current");
    assert_eq!(snapshot.generation, current + 1);
    assert_eq!(
        snapshot.payload["tokens"]["refresh_token"],
        "fake-refresh-token-generation-2"
    );
}

#[tokio::test]
async fn a_refresh_by_another_process_under_the_lock_is_adopted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(codex_answer())
        .expect(0)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let logins = Arc::new(HeldLogins::new(endpoints(&server)));
    // Another process holds the lock while the due login is requested: the
    // refresher waits for the lock, re-reads the key file and uses the
    // other process's result instead of presenting the retired token.
    let lock = lock_account_credentials(&store.config, &store.account).await.expect("lock");
    let refresher = {
        let logins = logins.clone();
        let config = store.config.clone();
        let account = store.account.clone();
        tokio::spawn(async move { logins.current(&config, &account).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    // "Another process" commits a refresh while holding the lock.
    write_account_credentials_while_locked(
        &store.config,
        &store.account,
        &codex_login(fresh(), NEW_REFRESH),
        None,
        None,
    )
    .await
    .expect("other process writes");
    drop(lock);
    let snapshot = refresher.await.expect("join").expect("current");
    assert_eq!(snapshot.payload["tokens"]["refresh_token"], NEW_REFRESH);
}

#[tokio::test]
async fn transient_failures_are_retried_at_most_once_per_interval() {
    let server = MockServer::start().await;
    let grants = Arc::new(AtomicUsize::new(0));
    struct FailOnce(Arc<AtomicUsize>);
    impl Respond for FailOnce {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(502)
            } else {
                codex_answer()
            }
        }
    }
    Mock::given(method("POST"))
        .respond_with(FailOnce(grants.clone()))
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let logins =
        HeldLogins::new(endpoints(&server)).with_retry_interval(Duration::from_millis(400));
    let first = logins.current(&store.config, &store.account).await.expect_err("5xx");
    assert_eq!(first.code(), REFRESH_UNAVAILABLE);
    // Within the interval: answered without another attempt.
    let second = logins.current(&store.config, &store.account).await.expect_err("gated");
    match second {
        HeldFailure::RefreshUnavailable { retry_after, .. } => {
            assert!(retry_after <= Duration::from_millis(400))
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(grants.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(450)).await;
    // After it: the `sent` journal's recovery presents the stored token once
    // more; the provider had not processed the 5xx'd grant, so it succeeds.
    let snapshot = logins.current(&store.config, &store.account).await.expect("recovered");
    assert_eq!(snapshot.payload["tokens"]["refresh_token"], NEW_REFRESH);
    assert_eq!(grants.load(Ordering::SeqCst), 2);
    assert_eq!(store.journal().await, None);
}

#[tokio::test]
async fn sync_answers_a_recorded_permanent_failure_and_clears_it_after_reauth() {
    let server = MockServer::start().await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(fresh(), OLD_REFRESH)).await;
    let logins = HeldLogins::new(endpoints(&server));
    let mut expired = store.account.clone();
    expired.status = AccountStatus::Expired;
    if let Some(holder) = expired.holder.as_mut() {
        holder.last_refresh_error = REUSE_DETECTED.into();
    }
    assert_eq!(
        logins.sync(&store.config, &expired).await,
        Err(HeldFailure::ReuseDetected)
    );
    assert_eq!(
        logins.current(&store.config, &expired).await.expect_err("permanent"),
        HeldFailure::ReuseDetected
    );
    // `ah credentials reauth` replaced the login and cleared the record.
    logins.sync(&store.config, &store.account).await.expect("synced");
    let snapshot = logins.current(&store.config, &store.account).await.expect("current");
    assert_eq!(snapshot.payload["tokens"]["refresh_token"], OLD_REFRESH);
}

/// A connection that read the registry just before a refresh recorded its
/// rejection syncs with a stale (still `active`) entry. That must not clear
/// the cached failure: the rejected token would be presented again, and an
/// interrupted refresh would then be misreported as reuse.
#[tokio::test]
async fn sync_with_an_entry_older_than_the_rejection_keeps_the_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({ "error": "invalid_grant" })))
        .expect(1)
        .mount(&server)
        .await;
    let store = Store::new(AgentSoftware::Codex, &codex_login(due(), OLD_REFRESH)).await;
    let stale = store.account.clone();
    let logins = HeldLogins::new(endpoints(&server));
    let expected = HeldFailure::NeedsLogin {
        reason: "invalid_grant".into(),
    };
    assert_eq!(
        logins.current(&store.config, &stale).await.expect_err("rejected"),
        expected
    );
    assert_eq!(
        logins.sync(&store.config, &stale).await,
        Err(expected.clone())
    );
    assert_eq!(
        logins.current(&store.config, &stale).await.expect_err("still rejected"),
        expected
    );
    // `expect(1)`: the rejected token was presented once only.
    server.verify().await;
}

#[test]
fn custody_labels_name_the_state() {
    let mut account = Account::new("a".into(), AgentSoftware::Codex);
    assert_eq!(custody_label(&account), None);
    account.holder = Some(HolderRecord::new(DEVICE, ""));
    assert_eq!(custody_label(&account).as_deref(), Some("held"));
    if let Some(holder) = account.holder.as_mut() {
        holder.last_refresh_error = REUSE_DETECTED.into();
    }
    assert_eq!(
        custody_label(&account).as_deref(),
        Some("held: needs login (reuse detected)")
    );
    if let Some(holder) = account.holder.as_mut() {
        holder.last_refresh_error = NEEDS_LOGIN.into();
        holder.last_refresh_error_reason = INTERRUPTED_REFRESH.into();
    }
    assert_eq!(
        custody_label(&account).as_deref(),
        Some("held: needs login (interrupted refresh)")
    );
    account.status = AccountStatus::Retired;
    assert_eq!(
        custody_label(&account),
        Some(format!("retired (held by device {DEVICE})"))
    );
}

#[test]
fn this_host_device_id_reads_only_the_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = CredentialsConfig {
        storage_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    assert_eq!(this_host_device_id(&config), None);
    std::fs::create_dir_all(dir.path().join("vault")).expect("vault dir");
    std::fs::write(
        dir.path().join(THIS_DEVICE_FILE),
        json!({ "version": 1, "id": DEVICE }).to_string(),
    )
    .expect("this-device");
    assert_eq!(this_host_device_id(&config).as_deref(), Some(DEVICE));
}

/// A login replaced by `ah credentials reauth` (a new token family) after a
/// refresh's answer was journaled as `received` must not get that stale
/// answer merged over it; the journal of its own token family is committed.
#[tokio::test]
async fn stale_received_journal_is_not_merged_over_a_reauthenticated_login() {
    let log = TestLog::new("held_stale_received_journal_after_reauth");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(codex_answer())
        .expect(0)
        .mount(&server)
        .await;
    const REAUTH_REFRESH: &str = "fake-refresh-token-new-family-0";
    // The journal answered a grant that presented OLD_REFRESH; the login on
    // disk is the re-authenticated one.
    let store = Store::new(AgentSoftware::Codex, &codex_login(fresh(), REAUTH_REFRESH)).await;
    let stale = RefreshJournal::Received {
        received_at: Utc::now(),
        presented_refresh_token_sha256: sha256_hex(OLD_REFRESH),
        response: TokenResponse {
            access_token: Some(jwt(fresh(), NEW_ACCESS_MARKER)),
            refresh_token: Some(NEW_REFRESH.into()),
            ..Default::default()
        },
    };
    write_journal(&store.config, &store.account, &stale).await.expect("journal");
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("not due after dropping the stale journal");
    log.append(format!("outcome {:?}", report.outcome));
    assert_eq!(report.outcome, RefreshOutcome::NotDue);
    assert_eq!(
        store.stored().await["tokens"]["refresh_token"],
        REAUTH_REFRESH,
        "the re-authenticated login is kept"
    );
    assert_eq!(store.journal().await, None, "the stale journal is removed");

    // A journal whose presented token is the stored one is committed.
    let own = RefreshJournal::Received {
        received_at: Utc::now(),
        presented_refresh_token_sha256: sha256_hex(REAUTH_REFRESH),
        response: TokenResponse {
            access_token: Some(jwt(fresh(), NEW_ACCESS_MARKER)),
            refresh_token: Some(NEW_REFRESH.into()),
            ..Default::default()
        },
    };
    write_journal(&store.config, &store.account, &own).await.expect("journal");
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("recovered");
    assert_eq!(report.outcome, RefreshOutcome::Recovered);
    assert_eq!(store.stored().await["tokens"]["refresh_token"], NEW_REFRESH);
    // Committing it again (a crash after the key file was replaced) is
    // still idempotent: the stored token is the one the answer issued.
    write_journal(&store.config, &store.account, &own).await.expect("journal");
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints(&server),
        &RefreshRequest::default(),
    )
    .await
    .expect("recovered again");
    assert_eq!(report.outcome, RefreshOutcome::Recovered);
    assert_eq!(store.journal().await, None);
}

/// Decision Q39: a held ChatGPT or grok login serves OpenCode sessions too,
/// a login without a holder record does not, and a name means the session's
/// own agent's account first.
#[test]
fn held_codex_and_grok_logins_serve_opencode_sessions() {
    let account = |name: &str, agent: AgentSoftware, held: bool| {
        let mut account = Account::new(name.to_string(), agent);
        if held {
            account.holder = Some(HolderRecord::new(DEVICE, ""));
        }
        account
    };
    let accounts = vec![
        account("work", AgentSoftware::Codex, true),
        account("chatgpt", AgentSoftware::Codex, true),
        account("unheld", AgentSoftware::Codex, false),
        account("supergrok", AgentSoftware::Grok, true),
        account("work", AgentSoftware::Opencode, false),
        account("zen", AgentSoftware::Opencode, false),
        account("claude", AgentSoftware::Claude, true),
    ];
    let names = |agent| {
        accounts_serving(&accounts, agent)
            .into_iter()
            .map(|account| format!("{}:{}", account.agent.cli_arg(), account.name))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(AgentSoftware::Opencode),
        vec![
            "opencode:work",
            "opencode:zen",
            "codex:chatgpt",
            "grok:supergrok"
        ]
    );
    // The family's own agents see their own accounts only.
    assert_eq!(
        names(AgentSoftware::Codex),
        vec!["codex:work", "codex:chatgpt", "codex:unheld"]
    );
    assert_eq!(names(AgentSoftware::Grok), vec!["grok:supergrok"]);
    assert!(account_serves_agent(&accounts[1], AgentSoftware::Opencode));
    assert!(!account_serves_agent(&accounts[2], AgentSoftware::Opencode));
    assert!(!account_serves_agent(&accounts[6], AgentSoftware::Opencode));
    assert!(!account_serves_agent(&accounts[5], AgentSoftware::Codex));
}

/// The review of G5: a new account must not shadow, or be shadowed by, an
/// account of another agent serving the same sessions.
#[test]
fn family_name_conflicts_are_found_across_the_agents_serving_a_session() {
    let account = |name: &str, agent: AgentSoftware, held: bool| {
        let mut account = Account::new(name.to_string(), agent);
        if held {
            account.holder = Some(HolderRecord::new(DEVICE, ""));
        }
        account
    };
    let accounts = vec![
        account("work-chatgpt", AgentSoftware::Opencode, false),
        account("held-codex", AgentSoftware::Codex, true),
        account("api-codex", AgentSoftware::Codex, false),
    ];
    let conflict = |name: &str, agent, held| {
        family_name_conflict(&accounts, name, agent, held)
            .map(|account| format!("{}:{}", account.agent.cli_arg(), account.name))
    };
    // A held Codex login named like an OpenCode account would be shadowed
    // for OpenCode sessions.
    assert_eq!(
        conflict("work-chatgpt", AgentSoftware::Codex, true),
        Some("opencode:work-chatgpt".into())
    );
    // An unheld Codex account serves Codex sessions only: no conflict.
    assert_eq!(conflict("work-chatgpt", AgentSoftware::Codex, false), None);
    // An OpenCode account named like a held Codex login would shadow it.
    assert_eq!(
        conflict("held-codex", AgentSoftware::Opencode, false),
        Some("codex:held-codex".into())
    );
    // A held grok login named like a held Codex login: both serve OpenCode.
    assert_eq!(
        conflict("held-codex", AgentSoftware::Grok, true),
        Some("codex:held-codex".into())
    );
    // An unheld Codex account never serves OpenCode sessions.
    assert_eq!(conflict("api-codex", AgentSoftware::Opencode, false), None);
    // The same agent is the registry's own check.
    assert_eq!(conflict("held-codex", AgentSoftware::Codex, true), None);
}

/// Decision Q57: the held ChatGPT and grok logins serve Goose sessions as
/// they serve OpenCode's (Goose's `chatgpt_codex` and `xai_oauth` providers
/// use the same OAuth clients); a Goose account and a held login of one name
/// would shadow each other for Goose sessions.
#[test]
fn held_codex_and_grok_logins_serve_goose_sessions() {
    let account = |name: &str, agent: AgentSoftware, held: bool| {
        let mut account = Account::new(name.to_string(), agent);
        if held {
            account.holder = Some(HolderRecord::new(DEVICE, ""));
        }
        account
    };
    let accounts = vec![
        account("chatgpt", AgentSoftware::Codex, true),
        account("unheld", AgentSoftware::Codex, false),
        account("supergrok", AgentSoftware::Grok, true),
        account("goose-key", AgentSoftware::Goose, false),
        account("zen", AgentSoftware::Opencode, false),
    ];
    let names: Vec<String> = accounts_serving(&accounts, AgentSoftware::Goose)
        .into_iter()
        .map(|account| format!("{}:{}", account.agent.cli_arg(), account.name))
        .collect();
    assert_eq!(
        names,
        vec!["goose:goose-key", "codex:chatgpt", "grok:supergrok"]
    );
    assert!(serves_held_families(AgentSoftware::Goose));
    assert!(serves_held_families(AgentSoftware::Opencode));
    assert!(!serves_held_families(AgentSoftware::Qwen));
    assert_eq!(
        account_agents_serving(AgentSoftware::Goose),
        vec![
            AgentSoftware::Goose,
            AgentSoftware::Codex,
            AgentSoftware::Grok
        ]
    );
    // Name conflicts across Goose and the families.
    assert_eq!(
        family_name_conflict(&accounts, "goose-key", AgentSoftware::Codex, true)
            .map(|account| account.agent),
        Some(AgentSoftware::Goose)
    );
    assert_eq!(
        family_name_conflict(&accounts, "chatgpt", AgentSoftware::Goose, false)
            .map(|account| account.agent),
        Some(AgentSoftware::Codex)
    );
    assert!(family_name_conflict(&accounts, "unheld", AgentSoftware::Goose, false).is_none());
}

fn amp_login(access_exp: DateTime<Utc>, refresh: &str) -> Value {
    json!({
        "auth_mode": "workos",
        "server_url": "https://ampcode.com/",
        "access_token": jwt(access_exp, "amp-access-0"),
        "refresh_token": refresh,
        "client_id": "client_fake01",
        // The token host is redirected like the others; the stored API URL
        // is the production origin.
        "api_url": "https://authapi.ampcode.com",
    })
}

/// G6: Amp's OAuth login is a held shape whose refresh is WorkOS's
/// form-encoded grant to `{api_url}/user_management/authenticate`, due by
/// the access token's JWT `exp`, and whose answer replaces both tokens.
#[tokio::test]
async fn amp_workos_login_is_refreshed_with_a_form_grant_and_rotates() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/user_management/authenticate"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!("refresh_token={OLD_REFRESH}")))
        .and(body_string_contains("client_id=client_fake01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user": { "id": "user_fake" },
            "access_token": jwt(Utc::now() + chrono::Duration::minutes(10), NEW_ACCESS_MARKER),
            "refresh_token": NEW_REFRESH,
        })))
        .expect(1)
        .mount(&server)
        .await;
    let login = amp_login(due(), OLD_REFRESH);
    let shape = HeldLoginShape::of(AgentSoftware::Amp, &login).expect("amp shape");
    assert_eq!(shape.name(), "amp-workos");
    assert_eq!(shape.refresh_token(&login), Some(OLD_REFRESH));
    assert!(shape.refresh_due(&login, Utc::now()));
    assert!(!shape.refresh_due(&amp_login(fresh(), OLD_REFRESH), Utc::now()));
    assert_eq!(
        access_expires_at(AgentSoftware::Amp, &login).map(|at| at.timestamp()),
        Some(due().timestamp())
    );

    let store = Store::new(AgentSoftware::Amp, &login).await;
    let endpoints = RefreshEndpoints::new(None)
        .expect("endpoints")
        .with_override("authapi.ampcode.com", &server.uri())
        .expect("amp override")
        .with_exchange_timeout(Duration::from_secs(2));
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints,
        &RefreshRequest::default(),
    )
    .await
    .expect("refresh");
    assert_eq!(report.outcome, RefreshOutcome::Committed);
    let stored = store.stored().await;
    assert_eq!(stored["refresh_token"], NEW_REFRESH);
    assert!(
        stored["access_token"]
            .as_str()
            .is_some_and(|token| jwt_exp(token).is_some_and(|exp| exp > Utc::now()))
    );
    // The client and API URL are kept for the next refresh.
    assert_eq!(stored["client_id"], "client_fake01");
    assert_eq!(stored["api_url"], "https://authapi.ampcode.com");
    assert_eq!(
        store.entry().await.holder.expect("holder").handed_over_refresh_token_sha256,
        sha256_hex(OLD_REFRESH),
        "the holder record keeps the custody hash"
    );
    // A presented-again (rotated-away) token is WorkOS's `invalid_grant`:
    // the login needs a new login on the proxy host.
    let rejection = ResponseTemplate::new(400).set_body_json(json!({
        "error": "invalid_grant",
        "error_description": "Refresh token already exchanged.",
    }));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/user_management/authenticate"))
        .respond_with(rejection)
        .mount(&server)
        .await;
    let endpoints = RefreshEndpoints::new(None)
        .expect("endpoints")
        .with_override("authapi.ampcode.com", &server.uri())
        .expect("amp override")
        .with_exchange_timeout(Duration::from_secs(2));
    let failure = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints,
        &RefreshRequest {
            expected_refresh_token_sha256: None,
            force: true,
        },
    )
    .await
    .expect_err("rejected");
    assert_eq!(failure.code(), NEEDS_LOGIN);
}

/// A Claude Code claude.ai login as `~/.claude/.credentials.json` holds it,
/// with an MCP server login beside it.
fn claude_login(expires_at: DateTime<Utc>, refresh: &str) -> Value {
    json!({
        "claudeAiOauth": {
            "accessToken": "sk-ant-oat01-fake-access-generation-0",
            "refreshToken": refresh,
            "expiresAt": expires_at.timestamp_millis(),
            "scopes": ["user:inference", "user:profile"],
            "subscriptionType": "max",
            "rateLimitTier": "default_claude_max_20x",
        },
        "mcpOAuth": { "fake-server": { "accessToken": "fake-mcp-token" } },
    })
}

/// G2 (Q40): Claude Code's login is a held shape, due when `expiresAt` is at
/// most five minutes away, whose refresh is Claude Code's own JSON grant to
/// `platform.claude.com/v1/oauth/token` (its client id and the login's
/// scopes), and whose answer replaces both tokens, `expiresAt` (in
/// milliseconds) and the scopes, keeping every other field. A setup token
/// or an API key is not held. A rotated-away token is `invalid_grant`.
#[tokio::test]
async fn claude_login_is_refreshed_with_its_json_grant_and_rotates() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/oauth/token"))
        .and(body_json(json!({
            "grant_type": "refresh_token",
            "refresh_token": OLD_REFRESH,
            "client_id": crate::claude::CLAUDE_OAUTH_CLIENT_ID,
            "scope": "user:inference user:profile",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "token_type": "Bearer",
            "access_token": NEW_ACCESS_MARKER,
            "refresh_token": NEW_REFRESH,
            "expires_in": 28_800,
            "scope": "user:inference user:profile user:sessions:claude_code",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let login = claude_login(due(), OLD_REFRESH);
    let shape = HeldLoginShape::of(AgentSoftware::Claude, &login).expect("claude shape");
    assert_eq!(shape.name(), "claude-ai-oauth");
    assert_eq!(shape.refresh_token(&login), Some(OLD_REFRESH));
    assert!(shape.refresh_due(&login, Utc::now()));
    assert!(!shape.refresh_due(&claude_login(fresh(), OLD_REFRESH), Utc::now()));
    assert_eq!(
        access_expires_at(AgentSoftware::Claude, &login).map(|at| at.timestamp()),
        Some(due().timestamp())
    );
    for static_login in [
        json!({ "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-fake-setup-token" }),
        json!({ "ANTHROPIC_API_KEY": "sk-ant-api03-fake-key" }),
        json!({ "claudeAiOauth": { "accessToken": "sk-ant-oat01-fake-no-refresh" } }),
    ] {
        assert_eq!(
            HeldLoginShape::of(AgentSoftware::Claude, &static_login),
            None,
            "{static_login}"
        );
    }

    let store = Store::new(AgentSoftware::Claude, &login).await;
    let endpoints = RefreshEndpoints::new(None)
        .expect("endpoints")
        .with_override("platform.claude.com", &server.uri())
        .expect("claude override")
        .with_exchange_timeout(Duration::from_secs(2));
    let before = Utc::now();
    let report = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints,
        &RefreshRequest::default(),
    )
    .await
    .expect("refresh");
    assert_eq!(report.outcome, RefreshOutcome::Committed);
    let stored = store.stored().await;
    let oauth = &stored["claudeAiOauth"];
    assert_eq!(oauth["refreshToken"], NEW_REFRESH);
    assert_eq!(oauth["accessToken"], NEW_ACCESS_MARKER);
    let expires = oauth["expiresAt"].as_i64().expect("expiresAt in milliseconds");
    assert!(
        expires >= (before + chrono::Duration::seconds(28_800)).timestamp_millis()
            && expires <= (Utc::now() + chrono::Duration::seconds(28_800)).timestamp_millis(),
        "expiresAt counts from the answer"
    );
    assert_eq!(
        oauth["scopes"],
        json!([
            "user:inference",
            "user:profile",
            "user:sessions:claude_code"
        ])
    );
    assert_eq!(oauth["subscriptionType"], "max", "the plan is kept");
    assert_eq!(
        stored["mcpOAuth"], login["mcpOAuth"],
        "other logins are kept"
    );
    assert!(!shape.refresh_due(&stored, Utc::now()));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/oauth/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "Refresh token not found or invalid",
        })))
        .mount(&server)
        .await;
    let endpoints = RefreshEndpoints::new(None)
        .expect("endpoints")
        .with_override("platform.claude.com", &server.uri())
        .expect("claude override")
        .with_exchange_timeout(Duration::from_secs(2));
    let failure = refresh_held_login(
        &store.config,
        &store.account,
        &endpoints,
        &RefreshRequest {
            expected_refresh_token_sha256: None,
            force: true,
        },
    )
    .await
    .expect_err("rejected");
    assert_eq!(failure.code(), NEEDS_LOGIN);
    assert_eq!(failure.reason(), "invalid_grant");
}

/// CLD-M1, operator decision 2026-11-26: a refresh refused because this host
/// is not a trusted device of the account is `trusted_device_required`, even
/// when it comes as a 401, and never a needs-login that a re-login would try
/// to repair. The stored login is kept.
#[tokio::test]
async fn trusted_device_refusal_is_not_an_expired_login() {
    for (status, body) in [
        (
            401,
            json!({ "error": { "type": "permission_error", "code": "untrusted_device" } }),
        ),
        (403, json!({ "error": "no_device_proof" })),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let login = claude_login(due(), OLD_REFRESH);
        let store = Store::new(AgentSoftware::Claude, &login).await;
        let endpoints = RefreshEndpoints::new(None)
            .expect("endpoints")
            .with_override("platform.claude.com", &server.uri())
            .expect("claude override")
            .with_exchange_timeout(Duration::from_secs(2));
        let failure = refresh_held_login(
            &store.config,
            &store.account,
            &endpoints,
            &RefreshRequest::default(),
        )
        .await
        .expect_err("refused");
        let refusal = crate::claude::trusted_device_refusal(body.to_string().as_bytes())
            .expect("a trusted-device body");
        assert_eq!(
            failure,
            HeldFailure::TrustedDeviceRequired {
                refusal: refusal.to_string()
            },
            "HTTP {status}"
        );
        assert_eq!(failure.code(), TRUSTED_DEVICE_REQUIRED);
        assert!(failure.is_permanent());
        let entry = store.entry().await;
        let holder = entry.holder.clone().expect("holder");
        assert_eq!(holder.last_refresh_error, TRUSTED_DEVICE_REQUIRED);
        assert_eq!(HeldFailure::recorded(&entry), Some(failure.clone()));
        assert_eq!(
            custody_label(&entry).as_deref(),
            Some(
                format!(
                    "held: trusted device required ({})",
                    refusal.replace('_', " ")
                )
                .as_str()
            )
        );
        assert_eq!(store.stored().await, login, "the stored login is kept");
        assert_eq!(store.journal().await, None);
    }
}
