// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launcher's registration of a session's connector record over the real
//! server (platform `specs/Third-Party-Web-Integration.md` § "Department SaaS
//! connector hosts through the out-of-uid broker", rule 5 first bullet and
//! decision 21; Department SaaS Connectors M8 slice E2b;
//! `specs/REST-Service/API.md` § "Register a session's connector record").
//!
//! What each test pins:
//!
//! - A registration made with the session's own credentials (its
//!   `AhSessionToken`), with a REST credential, with no token or with a token
//!   the server never minted is refused and writes nothing; the same request
//!   with the token the server minted for the session registers (the one
//!   variable changed).
//! - A token registers once and the approved call then reads the record; the
//!   spent token presented again, and a fresh token for the registered
//!   session, are refused and the record is unchanged.
//! - A token minted for one session registers nothing for another.
//! - Another organization cannot take a session's record: a token minted for
//!   the same session id in another organization registers only that
//!   organization's row, and the owning organization's registration and its
//!   approved calls' read are unaffected.
//! - The server keeps no token in the clear, and a spent token is erased.
//! - A body that does not parse spends nothing and tells nothing of the
//!   token: a valid token and a forged one get the same `400`, and the valid
//!   one still registers afterwards.
//!
//! What is real: the server, its router and every middleware layer on a
//! loopback port ([`RestHarness`]), its database, the session store and the
//! token issuer that mints the session's capability token, the record store,
//! and the read an approved call's plan is built from
//! (`session_connector_record::approved_call_session`). Mocks: none. The
//! registration tokens are minted with the server's own function, as the
//! executor mints one when it places a session; the executor's hand-over of
//! the token to a launcher is `executor::tests::managed_launch`'s, and a real
//! launcher's registration is `ah-cli`'s `session_registration_launch`.

mod common;

use std::sync::Arc;

use ah_extensions::approved_call::{
    ApprovedCallSession, SessionConnectorRecord, SessionTrustClassId,
};
use ah_extensions::connector_binding::{ConnectorBindingKind, ConnectorBindingSpec};
use ah_local_db::{SessionConnectorRecordStore, TenantContext};
use ah_rest_server::session_connector_record::{approved_call_session, mint_registration_token};
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

/// An organization other than the single-user server's own (tenant zero).
const OTHER_ORG: &str = "6d1f3a0e-2b4c-4e8a-9f70-1c2d3e4f5a6b";

fn third_party_record() -> SessionConnectorRecord {
    SessionConnectorRecord {
        trust_class: SessionTrustClassId::ThirdPartyNoStore,
        third_party_grant: true,
        frozen_bindings: vec![ConnectorBindingSpec {
            connector: "ledger".to_string(),
            service: "ledger".to_string(),
            credential: "ledger-write-key".to_string(),
            manifest_hosts: Some(vec!["api.ledger.test".to_string()]),
            kind: ConnectorBindingKind::ExecutorCredential,
        }],
    }
}

fn trusted_record() -> SessionConnectorRecord {
    SessionConnectorRecord {
        trust_class: SessionTrustClassId::TrustedLocal,
        third_party_grant: false,
        frozen_bindings: Vec::new(),
    }
}

fn body(token: &str, record: &SessionConnectorRecord) -> Value {
    json!({ "registration_token": token, "record": record })
}

fn route(harness: &RestHarness, session: &str) -> String {
    format!(
        "{}/api/v1/sessions/{session}/connector-record",
        harness.rest_url
    )
}

async fn post(
    client: &Client,
    url: &str,
    authorization: Option<String>,
    payload: &Value,
) -> (StatusCode, String) {
    let mut request = client.post(url).json(payload);
    if let Some(value) = authorization {
        request = request.header("authorization", value);
    }
    let response = request.send().await.expect("the server answers");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// What an approved call of `session` in tenant zero's organization would be
/// planned with.
async fn seen_by_an_approved_call(harness: &RestHarness, session: &str) -> ApprovedCallSession {
    approved_call_session(&harness.db, &TenantContext::default(), Some(session), false)
        .await
        .expect("the record reads back")
}

fn unregistered() -> ApprovedCallSession {
    ApprovedCallSession::Unregistered {
        server_under_third_party_grant: false,
    }
}

async fn start() -> RestHarness {
    RestHarness::start(Arc::new(TestTaskController::new())).await
}

async fn mint(harness: &RestHarness, org: &str, session: &str) -> String {
    mint_registration_token(&harness.db, org, session)
        .await
        .expect("mint a registration token")
}

/// Rule 5: "nothing at the session's uid can write the record: the session's
/// own requests … are never accepted as a registration".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_registration_with_the_sessions_own_or_any_other_credential_is_refused() {
    let harness = start().await;
    let client = Client::new();
    let session = harness.create_session().await;
    let url = route(&harness, &session);
    let session_token = harness
        .sdk_tokens
        .mint_session_capability_token(&session, &[])
        .expect("mint the session's capability token");
    let record = third_party_record();

    let refusals = [
        (
            "the session's capability token, no registration token",
            Some(format!("AhSessionToken {session_token}")),
            json!({ "record": record }),
        ),
        (
            "the session's capability token and a guessed registration token",
            Some(format!("AhSessionToken {session_token}")),
            body("ahsrt_guessed", &record),
        ),
        (
            "the session's capability token presented as the registration token",
            None,
            body(&session_token, &record),
        ),
        (
            "a REST credential and no registration token",
            Some("ApiKey some-rest-key".to_string()),
            json!({ "record": record }),
        ),
        (
            "a Bearer credential and an empty registration token",
            Some("Bearer some.jwt.value".to_string()),
            body("", &record),
        ),
        ("no credential at all", None, json!({ "record": record })),
    ];
    for (what, authorization, payload) in refusals {
        let session_credential = authorization
            .as_deref()
            .is_some_and(|value| value.starts_with("AhSessionToken "));
        let (status, text) = post(&client, &url, authorization, &payload).await;
        assert!(
            status.is_client_error(),
            "{what}: must be refused, got {status}: {text}"
        );
        if session_credential {
            // API.md: a session capability token is refused with 403 here, as
            // on every route that is not a session route.
            assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {text}");
        }
        assert_eq!(
            seen_by_an_approved_call(&harness, &session).await,
            unregistered(),
            "{what}: nothing may be written"
        );
    }

    // The one variable changed: the token the server minted for the session.
    let token = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &session).await;
    let (status, text) = post(&client, &url, None, &body(&token, &record)).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        ApprovedCallSession::Registered { record }
    );
}

/// Rule 5: the token is "valid for one registration of that session only",
/// and "a second registration for the same session is refused".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_registers_once_and_the_record_never_changes() {
    let harness = start().await;
    let client = Client::new();
    let session = harness.create_session().await;
    let url = route(&harness, &session);
    let first = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &session).await;
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        unregistered(),
        "minting registers nothing"
    );

    let (status, text) = post(&client, &url, None, &body(&first, &third_party_record())).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let registered = ApprovedCallSession::Registered {
        record: third_party_record(),
    };
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        registered
    );

    // The spent token, presented again with a laxer record.
    let (status, text) = post(&client, &url, None, &body(&first, &trusted_record())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert!(text.contains("invalid_registration_token"), "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        registered
    );

    // A fresh, valid token for the registered session.
    let second = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &session).await;
    let (status, text) = post(&client, &url, None, &body(&second, &trusted_record())).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.contains("session_already_registered"), "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        registered
    );
    // ...which it spent all the same.
    let (status, _) = post(&client, &url, None, &body(&second, &trusted_record())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// "valid for one registration of that session only": a token minted for one
/// session registers nothing for another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_for_one_session_cannot_register_another() {
    let harness = start().await;
    let client = Client::new();
    let (minted_for, other) = (
        harness.create_session().await,
        harness.create_session().await,
    );
    let token = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &minted_for).await;

    let (status, text) = post(
        &client,
        &route(&harness, &other),
        None,
        &body(&token, &trusted_record()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &other).await,
        unregistered()
    );
    assert_eq!(
        seen_by_an_approved_call(&harness, &minted_for).await,
        unregistered()
    );
    // Presented once, it is spent: it cannot register its own session either.
    let (status, _) = post(
        &client,
        &route(&harness, &minted_for),
        None,
        &body(&token, &third_party_record()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        seen_by_an_approved_call(&harness, &minted_for).await,
        unregistered()
    );
}

/// The E2a review finding: another organization that registers the same
/// session id first must not leave the owning organization with no record,
/// which a trusted-local server would read as a trusted session. The token
/// binds the session and the organization: the request names neither
/// organization, and each registration lands in its token's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_organization_cannot_take_a_sessions_record() {
    let harness = start().await;
    let client = Client::new();
    let session = harness.create_session().await;
    let url = route(&harness, &session);

    // Another organization, holding a token minted for the same session id in
    // its own organization, registers first, as a trusted session.
    let intruder = mint(&harness, OTHER_ORG, &session).await;
    let (status, text) = post(&client, &url, None, &body(&intruder, &trusted_record())).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        unregistered(),
        "another organization's registration is not the owning organization's record"
    );

    // The owning organization's launcher still registers, and its approved
    // calls read its own record.
    let owner = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &session).await;
    let (status, text) = post(&client, &url, None, &body(&owner, &third_party_record())).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        ApprovedCallSession::Registered {
            record: third_party_record()
        }
    );

    // A token of the other organization's own session cannot write the owning
    // organization's session either.
    let other_session = harness.create_session().await;
    let elsewhere = mint(&harness, OTHER_ORG, &other_session).await;
    let victim = harness.create_session().await;
    let (status, _) = post(
        &client,
        &route(&harness, &victim),
        None,
        &body(&elsewhere, &trusted_record()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        seen_by_an_approved_call(&harness, &victim).await,
        unregistered()
    );
    let store = SessionConnectorRecordStore::for_database(&harness.db);
    assert_eq!(store.load(OTHER_ORG, &victim).await.expect("load"), None);
}

/// Decision 21: the server "accepts the token once and erases it"; it keeps
/// only the token's hash while the token is outstanding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_keeps_no_token_in_the_clear_and_erases_a_spent_one() {
    use sqlx::Row as _;
    let harness = start().await;
    let client = Client::new();
    let session = harness.create_session().await;
    let token = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &session).await;
    let stored = || async {
        sqlx::query("SELECT org_id, session_id, token_hash FROM session_registration_tokens")
            .fetch_all(harness.db.pool())
            .await
            .expect("read the token table")
            .into_iter()
            .map(|row| {
                (
                    row.try_get::<String, _>("org_id").unwrap(),
                    row.try_get::<String, _>("session_id").unwrap(),
                    row.try_get::<String, _>("token_hash").unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let outstanding = stored().await;
    assert_eq!(outstanding.len(), 1, "{outstanding:?}");
    let (org, minted_for, hash) = &outstanding[0];
    assert_eq!(
        (org.as_str(), minted_for.as_str()),
        (ah_local_db::DEFAULT_TENANT_ID, session.as_str())
    );
    let secret = token.strip_prefix("ahsrt_").unwrap_or(&token);
    assert!(
        secret.len() >= 64,
        "256 random bits, hex-encoded: {}",
        secret.len()
    );
    assert!(
        !hash.contains(secret) && hash != &token,
        "the token is kept only as its hash"
    );

    let (status, text) = post(
        &client,
        &route(&harness, &session),
        None,
        &body(&token, &trusted_record()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert_eq!(stored().await, Vec::new(), "the spent token is erased");
}

/// API.md: "`400` `invalid_registration`: the body does not parse; nothing is
/// spent." Nor is it an oracle: the answer is the same whether the token in
/// the unparsable body is the session's or forged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_does_not_parse_spends_nothing_and_tells_nothing() {
    let harness = start().await;
    let client = Client::new();
    let session = harness.create_session().await;
    let url = route(&harness, &session);
    let token = mint(&harness, ah_local_db::DEFAULT_TENANT_ID, &session).await;
    let unparsable = |token: &str| {
        json!({
            "registration_token": token,
            "record": { "trust_class": "trusted-local" },
        })
    };

    let (valid_status, valid_text) = post(&client, &url, None, &unparsable(&token)).await;
    let forged = "ahsrt_0000000000000000000000000000000000000000000000000000000000000000";
    let (forged_status, forged_text) = post(&client, &url, None, &unparsable(forged)).await;
    assert_eq!(valid_status, StatusCode::BAD_REQUEST, "{valid_text}");
    assert!(valid_text.contains("invalid_registration"), "{valid_text}");
    assert_eq!(
        (valid_status, valid_text),
        (forged_status, forged_text),
        "the answer must not depend on the token"
    );
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        unregistered()
    );

    // Nothing was spent: the same token registers.
    let (status, text) = post(&client, &url, None, &body(&token, &trusted_record())).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert_eq!(
        seen_by_an_approved_call(&harness, &session).await,
        ApprovedCallSession::Registered {
            record: trusted_record()
        }
    );
}
