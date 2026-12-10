// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An authenticated user reads and acts only on their own notifications.
//!
//! Issue `issues/2026-12-10-any-user-can-read-answer-and-reassign-another-users-notifications-in-the-same-tenant.org`
//! (Security: notification recipient check). Two users of one tenant, Alice
//! and Bob, share one notification store behind the real
//! [`notifications_router`]. A notification addressed to Bob must not be
//! listed for Alice through `?recipient_user=bob`, and Alice must not read
//! it, its deliveries or its correlation, acknowledge it, answer it or
//! reassign it by id: the by-id routes answer `404` (as another user's push
//! subscription id is answered, `specs/Notification-Routing.md` § Push
//! subscriptions), the listing `403` (as an authenticated caller naming
//! another user is refused there). Each refusal is checked against the
//! store too: Bob's notification is left exactly as it was.
//!
//! The controls: Bob does each of these on his own notification, and a
//! single-user daemon (no authenticated caller) still names the recipient
//! with `?recipient_user=` and acts by id, as the spec keeps it.
//!
//! The spec states no admin rule for the notification routes and the
//! calling-user extension carries no role, so no admin path is tested.

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::sync::Arc;

use ah_notification_routing::{
    CallingUser, DeliveryState, Notification, NotificationApiState, NotificationRecipient,
    NotificationState, NotificationStore, SinkRegistry, TenantId, WebUiInboxSink,
    notifications_router,
};
use axum::Extension;
use reqwest::StatusCode;
use support::TestLog;

const ORG: &str = "org-recipient-access";
const ALICE: &str = "alice@acme.dev";
const BOB: &str = "bob@acme.dev";
/// A word only Bob's notification carries, so a body that leaks it is caught.
const BOBS_SECRET: &str = "bob-only-draft-7f3a";

/// One user's view of the shared store: the real router, served with that
/// user as the authenticated caller (`None`: a single-user daemon).
struct Served {
    base: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn open_store(dir: &tempfile::TempDir) -> Arc<NotificationStore> {
    Arc::new(
        NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            dir.path().join("notifications.sqlite").display()
        ))
        .await
        .expect("open + migrate the notification database"),
    )
}

async fn serve_as(store: Arc<NotificationStore>, user: Option<&str>) -> Served {
    let registry = SinkRegistry::new();
    registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
    let state = NotificationApiState::new(store, registry);
    let app =
        notifications_router(state)
            .layer(Extension(TenantId(ORG.to_string())))
            .layer(Extension(CallingUser {
                user_id: user.map(str::to_string),
            }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    // Bounded even if a test panics before the guard aborts it.
    let server = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(60), async move {
            axum::serve(listener, app).await
        })
        .await
        .ok();
    });
    Served { base, server }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("client")
}

/// Publish a notification addressed to `recipient`, as Bob's own daemon
/// view would, and return it.
async fn publish_to(base: &str, recipient: &str, expect_response: bool) -> Notification {
    let (kind, correlation) = if expect_response {
        ("FeedbackRequest", Some("corr-recipient-access"))
    } else {
        ("TaskCompletion", None)
    };
    let response = client()
        .post(format!("{base}/notifications"))
        .json(&serde_json::json!({
            "recipient": {"kind": "user", "id": recipient},
            "kind": kind,
            "urgency": "Medium",
            "source": {"kind": "infrastructure", "component": "recipient-access-test"},
            "payload": {
                "title": format!("for {recipient}: {BOBS_SECRET}"),
                "body": "a draft only its recipient may see",
                "body_format": "text",
                "attachments": [],
                "extras": {}
            },
            "expect_response": expect_response,
            "correlation_id": correlation,
        }))
        .send()
        .await
        .expect("publish");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, StatusCode::CREATED, "publish: {body}");
    serde_json::from_str(&body).expect("a notification")
}

/// The stored row, read past the REST layer.
async fn stored(store: &NotificationStore, id: &Notification) -> Notification {
    store
        .get_notification(ORG, id.id)
        .await
        .expect("read the store")
        .expect("the notification still exists")
}

/// `status` must be `expected`, and the body must not carry Bob's content.
fn assert_refused(
    log: &mut TestLog,
    what: &str,
    status: StatusCode,
    body: &str,
    expected: StatusCode,
) {
    log.record(format!("{what}: {status} {body}"));
    assert_eq!(
        status, expected,
        "{what}: Alice acted on Bob's notification; the route answered {status} with {body}"
    );
    assert!(
        !body.contains(BOBS_SECRET),
        "{what}: the refusal leaked Bob's notification: {body}"
    );
}

// ---------------------------------------------------------------------------
// Alice on Bob's notification: each operation refused, nothing changed.
// ---------------------------------------------------------------------------

/// `GET /notifications?recipient_user=bob` as Alice is refused and lists
/// nothing of Bob's.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_another_user_cannot_list_a_users_inbox_by_recipient_user() {
    let mut log = TestLog::new("recipient-access-list");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let alice = serve_as(store.clone(), Some(ALICE)).await;
    publish_to(&bob.base, BOB, true).await;

    let response = client()
        .get(format!("{}/notifications?recipient_user={BOB}", alice.base))
        .send()
        .await
        .expect("list");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_refused(
        &mut log,
        "list ?recipient_user=bob",
        status,
        &body,
        StatusCode::FORBIDDEN,
    );
}

/// `GET /notifications/{id}` (and its `/deliveries` and `/correlated`) on
/// Bob's notification as Alice answers `404`, as for an id that does not
/// exist.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_another_user_cannot_get_a_users_notification_by_id() {
    let mut log = TestLog::new("recipient-access-get");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let alice = serve_as(store.clone(), Some(ALICE)).await;
    let notification = publish_to(&bob.base, BOB, true).await;

    for path in ["", "/deliveries", "/correlated"] {
        let response = client()
            .get(format!(
                "{}/notifications/{}{path}",
                alice.base, notification.id
            ))
            .send()
            .await
            .expect("get");
        let status = response.status();
        let body = response.text().await.expect("body");
        assert_refused(
            &mut log,
            &format!("GET /notifications/{{id}}{path}"),
            status,
            &body,
            StatusCode::NOT_FOUND,
        );
    }
}

/// `POST /notifications/{id}/acknowledge` on Bob's notification as Alice
/// answers `404` and does not complete it.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_another_user_cannot_acknowledge_a_users_notification() {
    let mut log = TestLog::new("recipient-access-ack");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let alice = serve_as(store.clone(), Some(ALICE)).await;
    // No response expected: an acknowledgement would complete it.
    let notification = publish_to(&bob.base, BOB, false).await;
    let before = stored(&store, &notification).await;

    let response = client()
        .post(format!(
            "{}/notifications/{}/acknowledge",
            alice.base, notification.id
        ))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("acknowledge");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_refused(
        &mut log,
        "acknowledge",
        status,
        &body,
        StatusCode::NOT_FOUND,
    );
    let after = stored(&store, &notification).await;
    assert_eq!(
        after.state, before.state,
        "Alice's acknowledgement changed Bob's notification"
    );
    // What an acknowledgement moves is a delivery: none of Bob's may be.
    let deliveries = store.list_deliveries(notification.id).await.expect("deliveries");
    log.record(format!("deliveries after: {deliveries:?}"));
    assert!(
        !deliveries.is_empty(),
        "Bob's notification was delivered to his inbox"
    );
    assert!(
        deliveries.iter().all(|delivery| delivery.state != DeliveryState::Acknowledged),
        "Alice acknowledged Bob's delivery: {deliveries:?}"
    );
}

/// `POST /notifications/{id}/respond` on Bob's notification as Alice answers
/// `404` and records no response: the notification still waits for Bob.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_another_user_cannot_respond_to_a_users_notification() {
    let mut log = TestLog::new("recipient-access-respond");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let alice = serve_as(store.clone(), Some(ALICE)).await;
    let notification = publish_to(&bob.base, BOB, true).await;
    let before = stored(&store, &notification).await;

    let response = client()
        .post(format!(
            "{}/notifications/{}/respond",
            alice.base, notification.id
        ))
        .json(&serde_json::json!({"kind": "text", "value": "approved on Bob's behalf"}))
        .send()
        .await
        .expect("respond");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_refused(&mut log, "respond", status, &body, StatusCode::NOT_FOUND);
    let after = stored(&store, &notification).await;
    assert_eq!(
        after.state, before.state,
        "Alice's response changed Bob's notification"
    );
    assert_ne!(after.state, NotificationState::Completed);
    let deliveries = store.list_deliveries(notification.id).await.expect("deliveries");
    assert!(
        deliveries.iter().all(|delivery| delivery.response_payload.is_none()),
        "Alice's response was recorded on Bob's notification: {deliveries:?}"
    );
}

/// `POST /notifications/{id}/reassign` of Bob's notification to Alice, as
/// Alice, answers `404` and leaves it addressed to Bob.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_another_user_cannot_reassign_a_users_notification() {
    let mut log = TestLog::new("recipient-access-reassign");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let alice = serve_as(store.clone(), Some(ALICE)).await;
    let notification = publish_to(&bob.base, BOB, true).await;

    let response = client()
        .post(format!(
            "{}/notifications/{}/reassign",
            alice.base, notification.id
        ))
        .json(&serde_json::json!({"recipient": {"kind": "user", "id": ALICE}}))
        .send()
        .await
        .expect("reassign");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_refused(&mut log, "reassign", status, &body, StatusCode::NOT_FOUND);
    let after = stored(&store, &notification).await;
    assert_eq!(
        after.recipient,
        NotificationRecipient::User(BOB.to_string()),
        "Alice took Bob's notification"
    );
}

// ---------------------------------------------------------------------------
// Controls: the recipient, and a single-user daemon, keep every operation.
// ---------------------------------------------------------------------------

/// Bob lists (with and without naming himself), reads, acknowledges,
/// answers and reassigns his own notifications.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_the_recipient_reads_and_acts_on_their_own_notifications() {
    let mut log = TestLog::new("recipient-access-own");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let http = client();
    let to_answer = publish_to(&bob.base, BOB, true).await;
    let to_ack = publish_to(&bob.base, BOB, false).await;
    let to_reassign = publish_to(&bob.base, BOB, true).await;

    for query in ["", &format!("?recipient_user={BOB}")] {
        let response = http
            .get(format!("{}/notifications{query}", bob.base))
            .send()
            .await
            .expect("list");
        let status = response.status();
        let body = response.text().await.expect("body");
        log.record(format!("list {query:?}: {status} {body}"));
        assert_eq!(
            status,
            StatusCode::OK,
            "Bob lists his inbox ({query:?}): {body}"
        );
        let rows: Vec<Notification> = serde_json::from_str(&body).expect("rows");
        assert_eq!(
            rows.len(),
            3,
            "Bob sees his three notifications ({query:?}): {body}"
        );
    }
    for path in ["", "/deliveries", "/correlated"] {
        let response = http
            .get(format!("{}/notifications/{}{path}", bob.base, to_answer.id))
            .send()
            .await
            .expect("get");
        let status = response.status();
        let body = response.text().await.expect("body");
        log.record(format!("GET {path:?}: {status}"));
        assert_eq!(
            status,
            StatusCode::OK,
            "Bob reads his notification {path:?}: {body}"
        );
    }

    let response = http
        .post(format!(
            "{}/notifications/{}/acknowledge",
            bob.base, to_ack.id
        ))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("acknowledge");
    assert_eq!(
        response.status(),
        StatusCode::NO_CONTENT,
        "Bob acknowledges his own"
    );
    assert_eq!(
        stored(&store, &to_ack).await.state,
        NotificationState::Completed
    );

    let response = http
        .post(format!(
            "{}/notifications/{}/respond",
            bob.base, to_answer.id
        ))
        .json(&serde_json::json!({"kind": "text", "value": "yes"}))
        .send()
        .await
        .expect("respond");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, StatusCode::OK, "Bob answers his own: {body}");
    assert_eq!(
        stored(&store, &to_answer).await.state,
        NotificationState::Completed
    );

    // Handing his own notification to Alice is what reassign is for.
    let response = http
        .post(format!(
            "{}/notifications/{}/reassign",
            bob.base, to_reassign.id
        ))
        .json(&serde_json::json!({"recipient": {"kind": "user", "id": ALICE}}))
        .send()
        .await
        .expect("reassign");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, StatusCode::OK, "Bob reassigns his own: {body}");
    assert_eq!(
        stored(&store, &to_reassign).await.recipient,
        NotificationRecipient::User(ALICE.to_string())
    );
}

/// A notification Bob hands to Alice is Alice's: she reads it, and Bob, no
/// longer its recipient, does not.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_a_reassigned_notification_belongs_to_its_new_recipient_only() {
    let mut log = TestLog::new("recipient-access-after-reassign");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let bob = serve_as(store.clone(), Some(BOB)).await;
    let alice = serve_as(store.clone(), Some(ALICE)).await;
    let http = client();
    let notification = publish_to(&bob.base, BOB, true).await;

    let response = http
        .post(format!(
            "{}/notifications/{}/reassign",
            bob.base, notification.id
        ))
        .json(&serde_json::json!({"recipient": {"kind": "user", "id": ALICE}}))
        .send()
        .await
        .expect("reassign");
    assert_eq!(response.status(), StatusCode::OK, "Bob reassigns his own");

    let response = http
        .get(format!("{}/notifications/{}", alice.base, notification.id))
        .send()
        .await
        .expect("get");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the new recipient reads it"
    );
    let response = http
        .get(format!("{}/notifications/{}", bob.base, notification.id))
        .send()
        .await
        .expect("get");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_refused(
        &mut log,
        "old recipient GET",
        status,
        &body,
        StatusCode::NOT_FOUND,
    );
}

/// A single-user daemon authenticates no user: there the request names the
/// recipient with `?recipient_user=` and acts by id, as the spec keeps it.
///
/// @tag security
/// @spec specs/Notification-Routing.md
#[tokio::test]
async fn test_a_single_user_daemon_names_the_recipient_and_acts_by_id() {
    let mut log = TestLog::new("recipient-access-single-user");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir).await;
    let local = serve_as(store.clone(), None).await;
    let http = client();
    let notification = publish_to(&local.base, BOB, true).await;

    let response = http
        .get(format!("{}/notifications?recipient_user={BOB}", local.base))
        .send()
        .await
        .expect("list");
    let status = response.status();
    let body = response.text().await.expect("body");
    log.record(format!("list: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains(BOBS_SECRET),
        "the named inbox is listed: {body}"
    );

    let response = http
        .get(format!("{}/notifications/{}", local.base, notification.id))
        .send()
        .await
        .expect("get");
    assert_eq!(response.status(), StatusCode::OK);
    let response = http
        .post(format!(
            "{}/notifications/{}/respond",
            local.base, notification.id
        ))
        .json(&serde_json::json!({"kind": "text", "value": "yes"}))
        .send()
        .await
        .expect("respond");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        stored(&store, &notification).await.state,
        NotificationState::Completed
    );
}
