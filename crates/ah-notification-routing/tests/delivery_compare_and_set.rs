// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An acknowledgement made while a notification is being delivered is kept.
//!
//! `/acknowledge` moves a delivery to `acknowledged`, a terminal delivery state
//! (`specs/Public/Notification-Routing.md` § "Inbox State Machine" and
//! § "Notifications"). The router stores a notification before it delivers it,
//! so the inbox lists it, and its recipient can acknowledge it, while a sink is
//! still delivering it. The router's own transitions that follow the sink's
//! answer (`delivering` → `delivered`, or `failed`) must then leave the
//! acknowledged delivery as it is: the Spend Circuit-Breakers trip escalation
//! reads "acknowledged" from the deliveries, and a lost acknowledgement pages the
//! next person although the recipient took the page
//! (`specs/Spend-Circuit-Breakers.md` § "Workspace-Template Circuit Breaker",
//! "Escalation").
//!
//! The sink here acknowledges the notification from inside `Sink::deliver`, the
//! widest form of that window, so the interleaving is deterministic rather than
//! a race the test hopes to hit. The store-level scenarios drive the same
//! transitions directly against every terminal state, and one runs the
//! router's move while an acknowledgement of the same delivery is written but
//! not yet committed, which only a compare made by the writing statement
//! itself refuses.
//!
//! Every scenario runs on both inbox backends: the SQLite file, and PostgreSQL
//! (the single-owner PostgreSQL mode, `src/postgres_inbox.rs`). The PostgreSQL
//! half needs `DATABASE_URL` (`support/postgres_cluster.rs`) and refuses to pass
//! without it.

use ah_notification_routing::{
    BasicNotificationRouter, Delivery, DeliveryReceipt, DeliveryState, DeliveryTransition,
    NewNotification, Notification, NotificationRouter, NotificationState, NotificationStore,
    ResponsePayload, Sink, SinkCapabilities, SinkError, SinkKind, SinkRegistry, StoreError,
    WEBUI_INBOX_SINK_ID, WebUiInboxSink,
};
use async_trait::async_trait;
use sqlx::{ConnectOptions as _, Connection as _};
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "support/postgres_cluster.rs"]
mod postgres_cluster;

const ORG: &str = "org-cas";

/// Which store keeps the inbox tables.
#[derive(Debug, Clone, Copy)]
enum Backend {
    Sqlite,
    Postgres,
}

/// A migrated store on `backend`. The temporary directory holds the SQLite
/// file (the per-host file the PostgreSQL mode keeps for the agent queue), so
/// it lives as long as the store.
struct Fixture {
    store: Arc<NotificationStore>,
    /// The SQLite file, which keeps the inbox tables on [`Backend::Sqlite`].
    sqlite_path: PathBuf,
    /// The PostgreSQL database that keeps them on [`Backend::Postgres`].
    postgres_url: Option<String>,
    _dir: tempfile::TempDir,
}

async fn store_on(backend: Backend) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite_path = dir.path().join("inbox.sqlite");
    let store = NotificationStore::open_at_url(&format!("sqlite:{}", sqlite_path.display()))
        .await
        .expect("open the SQLite store");
    let (store, postgres_url) = match backend {
        Backend::Sqlite => (store, None),
        Backend::Postgres => {
            let (_name, url) = postgres_cluster::fresh_database().await;
            let store = store
                .with_postgres_hub_at_url(&url)
                .await
                .expect("move the inbox to PostgreSQL");
            assert!(store.inbox_in_postgres(), "the inbox is in PostgreSQL");
            (store, Some(url))
        }
    };
    Fixture {
        store: Arc::new(store),
        sqlite_path,
        postgres_url,
        _dir: dir,
    }
}

fn notification(expect_response: bool) -> NewNotification {
    serde_json::from_value(serde_json::json!({
        "recipient": {"kind": "user", "id": "user-1"},
        "kind": "ErrorEscalation",
        "urgency": "High",
        "source": {"kind": "infrastructure", "component": "delivery_compare_and_set-test"},
        "payload": {
            "title": "A spend breaker tripped",
            "body": "body",
            "body_format": "markdown",
            "attachments": [],
            "extras": {}
        },
        "expect_response": expect_response,
        "idempotency_key": null
    }))
    .expect("a valid NewNotification")
}

/// What [`AcknowledgingSink`] answers the router after it acknowledged.
#[derive(Debug, Clone, Copy)]
enum SinkAnswer {
    Delivered,
    Failed,
}

/// The WebUI inbox sink, except that while it delivers, the recipient
/// acknowledges the notification through the store, as `POST
/// /api/v1/notifications/{id}/acknowledge` does. It then answers the router
/// with `answer`.
struct AcknowledgingSink {
    inner: WebUiInboxSink,
    store: Arc<NotificationStore>,
    answer: SinkAnswer,
    /// The notification acknowledged, and its delivery's state when the
    /// acknowledgement was made: the proof that it was made during the
    /// delivery, not before or after it.
    acknowledged: Mutex<Option<(uuid::Uuid, DeliveryState)>>,
}

impl AcknowledgingSink {
    fn new(store: Arc<NotificationStore>, answer: SinkAnswer) -> Arc<Self> {
        Arc::new(Self {
            inner: WebUiInboxSink::new(store.clone()),
            store,
            answer,
            acknowledged: Mutex::new(None),
        })
    }

    /// The notification the sink acknowledged, and its delivery's state then.
    fn acknowledged(&self) -> Option<(uuid::Uuid, DeliveryState)> {
        *self.acknowledged.lock().expect("lock")
    }
}

fn sink_error(error: impl std::fmt::Display) -> SinkError {
    SinkError::Internal(error.to_string())
}

#[async_trait]
impl Sink for AcknowledgingSink {
    fn sink_id(&self) -> &str {
        self.inner.sink_id()
    }

    fn sink_kind(&self) -> SinkKind {
        self.inner.sink_kind()
    }

    fn capabilities(&self) -> SinkCapabilities {
        self.inner.capabilities()
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        let receipt = self.inner.deliver(notif, delivery, sink_config).await?;
        let state = self.store.get_delivery(delivery.id).await.map_err(sink_error)?.state;
        *self.acknowledged.lock().expect("lock") = Some((notif.id, state));
        self.store
            .acknowledge_notification(ORG, notif.id, Some("user-1"), None)
            .await
            .map_err(sink_error)?;
        match self.answer {
            SinkAnswer::Delivered => Ok(receipt),
            SinkAnswer::Failed => Err(SinkError::Transient(
                "the provider timed out after the recipient acknowledged".to_string(),
            )),
        }
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        self.inner.retract(delivery).await
    }

    async fn is_available(&self) -> bool {
        self.inner.is_available().await
    }
}

/// A router over `fixture`'s store whose only sink is `sink`.
fn router_with(fixture: &Fixture, sink: Arc<AcknowledgingSink>) -> BasicNotificationRouter {
    let registry = SinkRegistry::new();
    registry.register(sink);
    BasicNotificationRouter::new(fixture.store.clone(), registry, ORG.to_string())
}

/// The scenario of the defect: the router's `delivered` transition after the
/// sink returns must not overwrite the acknowledgement the recipient made while
/// the sink was delivering.
async fn the_router_keeps_an_acknowledgement_made_during_delivery(backend: Backend) {
    let fixture = store_on(backend).await;
    let sink = AcknowledgingSink::new(fixture.store.clone(), SinkAnswer::Delivered);
    let router = router_with(&fixture, sink.clone());

    let published = router.publish(notification(false)).await.expect("publish");

    assert_eq!(
        sink.acknowledged(),
        Some((published.id, DeliveryState::Delivering)),
        "the acknowledgement was made while the router was delivering"
    );
    let deliveries = fixture.store.list_deliveries(published.id).await.expect("list");
    assert_eq!(deliveries.len(), 1, "one sink, one delivery");
    assert_eq!(
        deliveries[0].state,
        DeliveryState::Acknowledged,
        "the router's delivered transition overwrote the acknowledgement"
    );
    assert!(
        deliveries[0].responded_at.is_some(),
        "the acknowledgement's time is kept"
    );
    assert_eq!(
        published.state,
        NotificationState::Completed,
        "a notification that expects no response completes"
    );
}

/// The same, when the sink fails after the recipient acknowledged: the
/// router's `failed` transition must not overwrite the acknowledgement either.
async fn the_router_keeps_an_acknowledgement_made_during_a_failed_delivery(backend: Backend) {
    let fixture = store_on(backend).await;
    let sink = AcknowledgingSink::new(fixture.store.clone(), SinkAnswer::Failed);
    let router = router_with(&fixture, sink.clone());

    let error = router.publish(notification(false)).await.expect_err("the only sink failed");

    let (id, state) = sink.acknowledged().expect("the sink acknowledged the notification");
    assert_eq!(
        state,
        DeliveryState::Delivering,
        "the acknowledgement was made while the router was delivering ({error})"
    );
    let deliveries = fixture.store.list_deliveries(id).await.expect("list");
    assert_eq!(deliveries.len(), 1, "one sink, one delivery");
    assert_eq!(
        deliveries[0].state,
        DeliveryState::Acknowledged,
        "the router's failed transition overwrote the acknowledgement"
    );
}

/// A notification that expects a response keeps waiting for it once
/// acknowledged (`specs/Public/Notification-Routing.md` § "Notifications":
/// "`/acknowledge` ... moves that delivery only"). When the acknowledgement was
/// made during the delivery, the delivery stays `acknowledged`, and the
/// response that follows through `/respond` (no sink hint) is recorded on it:
/// it is the notification's only delivery.
async fn a_response_after_an_acknowledgement_made_during_delivery_is_recorded(backend: Backend) {
    let fixture = store_on(backend).await;
    let sink = AcknowledgingSink::new(fixture.store.clone(), SinkAnswer::Delivered);
    let router = router_with(&fixture, sink.clone());

    let published = router.publish(notification(true)).await.expect("publish");
    assert_eq!(
        sink.acknowledged(),
        Some((published.id, DeliveryState::Delivering)),
        "{backend:?}: the acknowledgement was made while the router was delivering"
    );
    assert_eq!(
        published.state,
        NotificationState::AwaitingResponse,
        "{backend:?}: an acknowledged notification that expects a response awaits it"
    );

    let response = ResponsePayload::Selection {
        choice_id: "stop".to_string(),
    };
    let resolved = ah_notification_routing::record_response(
        &fixture.store,
        &SinkRegistry::new(),
        ORG,
        published.id,
        response.clone(),
        None,
    )
    .await
    .unwrap_or_else(|error| panic!("{backend:?}: the response is refused: {error}"))
    .expect("the notification is still open");

    assert_eq!(resolved.responded_via_sink, WEBUI_INBOX_SINK_ID);
    let deliveries = fixture.store.list_deliveries(published.id).await.expect("list");
    assert_eq!(deliveries.len(), 1, "one sink, one delivery");
    assert_eq!(
        deliveries[0].state,
        DeliveryState::Responded,
        "{backend:?}: the acknowledged delivery takes the response"
    );
    assert_eq!(deliveries[0].response_payload, Some(response));
    assert_eq!(
        resolved.notification.state,
        NotificationState::Completed,
        "{backend:?}: the response completes the notification"
    );
}

/// The payload a move to `state` records: a response for `responded`, nothing
/// otherwise.
fn response_for(state: DeliveryState) -> Option<ResponsePayload> {
    (state == DeliveryState::Responded).then(|| ResponsePayload::Selection {
        choice_id: "stop".to_string(),
    })
}

/// Store level: once a delivery is terminal, the transitions the router makes
/// around a sink call (`delivering`, then `delivered` or `failed`) leave the
/// whole row as it is, whatever terminal state it is in and whoever recorded
/// it first.
async fn the_routers_transitions_leave_a_terminal_delivery_as_it_is(backend: Backend) {
    let fixture = store_on(backend).await;
    let store = &fixture.store;
    for terminal in [
        DeliveryState::Acknowledged,
        DeliveryState::Responded,
        DeliveryState::Failed,
        DeliveryState::Superseded,
        DeliveryState::Expired,
    ] {
        let notif = store.create_notification(ORG, &notification(true)).await.expect("create");
        let delivery =
            store.create_delivery(notif.id, WEBUI_INBOX_SINK_ID).await.expect("delivery");
        store
            .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
            .await
            .expect("delivering");
        store
            .update_delivery_state(delivery.id, terminal, response_for(terminal).as_ref())
            .await
            .expect("the first terminal state is recorded");
        let recorded = store.get_delivery(delivery.id).await.expect("get");
        assert_eq!(
            recorded.state, terminal,
            "{backend:?}: {terminal:?} was recorded"
        );

        for later in [
            DeliveryState::Delivering,
            DeliveryState::Delivered,
            DeliveryState::Failed,
        ] {
            if later == terminal {
                continue;
            }
            let outcome = store
                .update_delivery_state(delivery.id, later, None)
                .await
                .expect("a refused move is not an error");
            assert_eq!(
                outcome,
                DeliveryTransition::Refused { current: terminal },
                "{backend:?}: a move to {later:?} reports the {terminal:?} state that refused it"
            );
            assert_eq!(
                store.get_delivery(delivery.id).await.expect("get"),
                recorded,
                "{backend:?}: a move to {later:?} changed the {terminal:?} delivery"
            );
        }
    }
}

/// A delivery stored and acknowledged before the router moved it to
/// `delivering` (the inbox lists the notification from the moment it is
/// stored): the router's `delivering` and `delivered` are refused, and no
/// attempt is counted.
async fn an_acknowledgement_before_the_router_starts_delivering_is_kept(backend: Backend) {
    let fixture = store_on(backend).await;
    let store = &fixture.store;
    let notif = store.create_notification(ORG, &notification(false)).await.expect("create");
    let delivery = store.create_delivery(notif.id, WEBUI_INBOX_SINK_ID).await.expect("delivery");
    store
        .acknowledge_notification(ORG, notif.id, Some("user-1"), None)
        .await
        .expect("acknowledge");
    let acknowledged = store.get_delivery(delivery.id).await.expect("get");
    assert_eq!(acknowledged.state, DeliveryState::Acknowledged);

    for later in [DeliveryState::Delivering, DeliveryState::Delivered] {
        assert_eq!(
            store.update_delivery_state(delivery.id, later, None).await.expect("move"),
            DeliveryTransition::Refused {
                current: DeliveryState::Acknowledged
            },
            "{backend:?}: {later:?}"
        );
    }
    let kept = store.get_delivery(delivery.id).await.expect("get");
    assert_eq!(kept, acknowledged, "{backend:?}: the row is unchanged");
    assert_eq!(
        kept.attempts, 0,
        "{backend:?}: a refused move counts no attempt"
    );
}

/// What the compare-and-set reports, and the moves it still makes: the
/// router's own path, a response after an acknowledgement (a notification that
/// expects a response still awaits it once acknowledged), and a response
/// recorded again on a responded delivery, which moves it nowhere and keeps
/// the later response. An acknowledgement after a response is refused: it
/// would downgrade the answer. A delivery that does not exist is still an
/// error.
async fn the_compare_and_set_reports_what_it_found(backend: Backend) {
    let fixture = store_on(backend).await;
    let store = &fixture.store;
    let notif = store.create_notification(ORG, &notification(true)).await.expect("create");
    let delivery = store.create_delivery(notif.id, WEBUI_INBOX_SINK_ID).await.expect("delivery");
    let id = delivery.id;
    let applied = |outcome: Result<DeliveryTransition, StoreError>, what: &str| {
        assert_eq!(
            outcome.expect(what),
            DeliveryTransition::Applied,
            "{backend:?}: {what}"
        );
    };

    applied(
        store.update_delivery_state(id, DeliveryState::Delivering, None).await,
        "pending → delivering",
    );
    applied(
        store.update_delivery_state(id, DeliveryState::Delivering, None).await,
        "delivering again",
    );
    assert_eq!(
        store.get_delivery(id).await.expect("get").attempts,
        1,
        "{backend:?}: only the entry into delivering counts an attempt"
    );
    applied(
        store.update_delivery_state(id, DeliveryState::Delivered, None).await,
        "delivering → delivered",
    );
    let delivered_at = store.get_delivery(id).await.expect("get").delivered_at;
    assert!(
        delivered_at.is_some(),
        "{backend:?}: delivered_at is stamped"
    );

    store
        .acknowledge_notification(ORG, notif.id, None, None)
        .await
        .expect("acknowledge");
    let acknowledged = store.get_delivery(id).await.expect("get");
    assert_eq!(acknowledged.state, DeliveryState::Acknowledged);
    assert_eq!(
        acknowledged.delivered_at, delivered_at,
        "{backend:?}: the first delivered_at is kept"
    );
    assert!(acknowledged.responded_at.is_some());
    for refused in [
        DeliveryState::Delivered,
        DeliveryState::Expired,
        DeliveryState::Superseded,
    ] {
        assert_eq!(
            store.update_delivery_state(id, refused, None).await.expect("move"),
            DeliveryTransition::Refused {
                current: DeliveryState::Acknowledged
            },
            "{backend:?}: acknowledged → {refused:?}"
        );
    }

    let first = ResponsePayload::Selection {
        choice_id: "pause".to_string(),
    };
    applied(
        store.update_delivery_state(id, DeliveryState::Responded, Some(&first)).await,
        "acknowledged → responded",
    );
    assert_eq!(
        store.get_delivery(id).await.expect("get").response_payload,
        Some(first),
        "{backend:?}: the response is recorded"
    );
    let second = ResponsePayload::Selection {
        choice_id: "stop".to_string(),
    };
    applied(
        store.update_delivery_state(id, DeliveryState::Responded, Some(&second)).await,
        "responded again",
    );
    let responded = store.get_delivery(id).await.expect("get");
    assert_eq!(
        responded.response_payload,
        Some(second),
        "{backend:?}: the later response replaces the earlier one"
    );
    assert_eq!(
        store
            .update_delivery_state(id, DeliveryState::Acknowledged, None)
            .await
            .expect("move"),
        DeliveryTransition::Refused {
            current: DeliveryState::Responded
        },
        "{backend:?}: an acknowledgement does not downgrade a response"
    );
    assert_eq!(
        store.get_delivery(id).await.expect("get"),
        responded,
        "{backend:?}: the refused acknowledgement wrote nothing"
    );

    assert!(
        matches!(
            store
                .update_delivery_state(uuid::Uuid::now_v7(), DeliveryState::Delivered, None)
                .await,
            Err(StoreError::DeliveryNotFound(_))
        ),
        "{backend:?}: a missing delivery is an error, not a refusal"
    );
}

/// An acknowledgement of a delivery written in a transaction held open, so
/// the delivery's row stays locked until [`Self::commit_once_waited_on`]: the
/// window in which `/acknowledge` has written a delivery and not yet
/// committed.
enum HeldAcknowledgement {
    Sqlite(sqlx::SqliteConnection),
    Postgres {
        held: Box<sqlx::PgConnection>,
        /// A second connection, which watches for a statement waiting on
        /// `held`'s row lock (`pg_stat_activity` is read once per
        /// transaction, so not from `held`).
        watch: Box<sqlx::PgConnection>,
    },
}

impl HeldAcknowledgement {
    async fn begin(fixture: &Fixture, delivery: uuid::Uuid) -> Self {
        match &fixture.postgres_url {
            None => {
                let mut held = sqlx::sqlite::SqliteConnectOptions::from_str(&format!(
                    "sqlite:{}",
                    fixture.sqlite_path.display()
                ))
                .expect("the SQLite URL")
                .connect()
                .await
                .expect("connect to the SQLite file");
                sqlx::query("BEGIN IMMEDIATE").execute(&mut held).await.expect("begin");
                sqlx::query(
                    "UPDATE notification_deliveries SET state = 'acknowledged' WHERE id = ?",
                )
                .bind(delivery.to_string())
                .execute(&mut held)
                .await
                .expect("acknowledge");
                Self::Sqlite(held)
            }
            Some(url) => {
                let mut held = sqlx::PgConnection::connect(url).await.expect("connect");
                sqlx::query("BEGIN").execute(&mut held).await.expect("begin");
                sqlx::query(
                    "UPDATE notification_deliveries SET state = 'acknowledged' WHERE id = $1",
                )
                .bind(delivery.to_string())
                .execute(&mut held)
                .await
                .expect("acknowledge");
                let watch = sqlx::PgConnection::connect(url).await.expect("connect");
                Self::Postgres {
                    held: Box::new(held),
                    watch: Box::new(watch),
                }
            }
        }
    }

    /// Commit the acknowledgement once another statement waits on its row
    /// (PostgreSQL), or after a pause in which a move started meanwhile
    /// reaches its write (SQLite, whose lock waits cannot be watched).
    async fn commit_once_waited_on(self) {
        match self {
            Self::Sqlite(mut held) => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                sqlx::query("COMMIT").execute(&mut held).await.expect("commit");
            }
            Self::Postgres {
                mut held,
                mut watch,
            } => {
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    let waiting: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM pg_stat_activity \
                         WHERE datname = current_database() \
                           AND pid <> pg_backend_pid() \
                           AND wait_event_type = 'Lock'",
                    )
                    .fetch_one(&mut *watch)
                    .await
                    .expect("watch the lock waits");
                    if waiting > 0 {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the move never waited on the acknowledged row"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                sqlx::query("COMMIT").execute(&mut *held).await.expect("commit");
            }
        }
    }
}

/// The compare is made by the statement that writes, not by a read before it.
/// The router's `delivered` runs while an acknowledgement of the same delivery
/// is written but not yet committed: it waits for the row, and once the
/// acknowledgement commits it is evaluated against the acknowledged row and
/// refused. A move that read the delivery first and wrote it afterwards (the
/// read-modify-write the store made before) would read `delivering` and
/// overwrite the acknowledgement once the row was released.
///
/// On PostgreSQL the acknowledgement commits only once the move waits on its
/// row lock, so the interleaving is certain. On SQLite it commits after a
/// pause; a move that started only after the commit is refused too, so the
/// pause decides what the test can catch, never whether a correct store
/// passes.
async fn a_move_made_while_an_acknowledgement_is_uncommitted_is_refused(backend: Backend) {
    let fixture = store_on(backend).await;
    let store = fixture.store.clone();
    let notif = store.create_notification(ORG, &notification(false)).await.expect("create");
    let delivery = store.create_delivery(notif.id, WEBUI_INBOX_SINK_ID).await.expect("delivery");
    store
        .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
        .await
        .expect("delivering");

    let held = HeldAcknowledgement::begin(&fixture, delivery.id).await;
    let router_move = tokio::spawn({
        let store = store.clone();
        async move { store.update_delivery_state(delivery.id, DeliveryState::Delivered, None).await }
    });
    held.commit_once_waited_on().await;

    assert_eq!(
        router_move
            .await
            .expect("the move ran")
            .expect("a refused move is not an error"),
        DeliveryTransition::Refused {
            current: DeliveryState::Acknowledged
        },
        "{backend:?}: the move is evaluated against the committed acknowledgement"
    );
    assert_eq!(
        store.get_delivery(delivery.id).await.expect("get").state,
        DeliveryState::Acknowledged,
        "{backend:?}: the acknowledgement is kept"
    );
}

/// Each scenario as one test per backend: `sqlite::<scenario>` and
/// `postgres::<scenario>`.
macro_rules! on_both_backends {
    ($($scenario:ident),+ $(,)?) => {
        mod sqlite {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $scenario() {
                    super::$scenario(super::Backend::Sqlite).await;
                }
            )+
        }
        mod postgres {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $scenario() {
                    super::$scenario(super::Backend::Postgres).await;
                }
            )+
        }
    };
}

on_both_backends!(
    the_router_keeps_an_acknowledgement_made_during_delivery,
    the_router_keeps_an_acknowledgement_made_during_a_failed_delivery,
    a_response_after_an_acknowledgement_made_during_delivery_is_recorded,
    the_routers_transitions_leave_a_terminal_delivery_as_it_is,
    a_move_made_while_an_acknowledgement_is_uncommitted_is_refused,
    an_acknowledgement_before_the_router_starts_delivering_is_kept,
    the_compare_and_set_reports_what_it_found,
);
