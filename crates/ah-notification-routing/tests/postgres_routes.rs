// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The routing store and the inbox on PostgreSQL (`src/postgres_routes.rs`,
//! `src/postgres_inbox.rs`), the store of the
//! single-owner PostgreSQL mode (`specs/One-Click-Cloud-Launchers.md`,
//! "Single-owner PostgreSQL mode"; `specs/Notification-Routing.md`, "Storage by
//! deployment profile"), against a real PostgreSQL.
//!
//! No mocks. `DATABASE_URL` names the throwaway cluster
//! `scripts/with-ephemeral-postgres.sh` starts (the tests refuse to pass when it
//! is unset rather than skipping), each test creates its own database, and the
//! SQLite half is a real file in a temp directory.
//!
//! * `routes_round_trip_in_postgres_and_never_touch_sqlite` is the one that
//!   fails if routing still writes SQLite: it creates, lists, patches and
//!   deletes through [`NotificationStore`], and between every step reads the
//!   PostgreSQL table and the SQLite file's `notification_routes` table
//!   directly.
//! * `inbox_round_trips_in_postgres_and_never_touches_sqlite`: the same for the
//!   inbox tables (`notifications`, `notification_deliveries`): every write
//!   path of the store, with PostgreSQL rows asserted and the SQLite file's
//!   inbox tables asserted empty after each step.
//! * `inbox_is_tenant_scoped_and_filtered_in_postgres`: the `org_id`
//!   predicate, the filters (state, open-only, kind matcher, limit), the unique
//!   idempotency key and the TTL reaper's candidate query against PostgreSQL.
//! * `routes_are_tenant_scoped_and_filtered_in_postgres`: the `org_id`
//!   predicate, the cross-tenant `RouteTenantMismatch`, the filters and the
//!   ordering behave as on SQLite.
//! * `the_routing_schema_migrates_once_and_refuses_drift`: the runner is
//!   idempotent (including two stores starting together) and refuses a table
//!   missing a column.

use ah_notification_routing::{
    DeliveryState, EscalationRow, FanoutMode, ListNotificationsFilters, ListRoutesFilter,
    MatchFilter, NewNotification, NewNotificationRoute, NewPushSubscription, NotificationRecipient,
    NotificationRoutePatch, NotificationState, NotificationStore, OwnerScope, PushRegistration,
    SinkKind, StoreError,
};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, Row};
use std::str::FromStr;

/// How many migrations `pg-migrations/` holds, each recorded once when applied.
fn migration_count() -> i64 {
    i64::try_from(ah_notification_routing::postgres_routes::POSTGRES_MIGRATION_FILES.len())
        .expect("few migrations")
}

fn admin_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

/// A fresh database of its own in the cluster, and the URL that reaches it.
async fn fresh_database() -> (String, String) {
    let name = format!("nr_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .connect()
        .await
        .expect("connect as the cluster superuser");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .expect("create db");
    admin.close().await.expect("close");
    let url = PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .database(&name)
        .to_url_lossy()
        .to_string();
    (name, url)
}

async fn pg_count(url: &str, sql: &str) -> i64 {
    let mut connection = PgConnectOptions::from_str(url)
        .expect("parse url")
        .connect()
        .await
        .expect("connect");
    let count: i64 = sqlx::query(sql).fetch_one(&mut connection).await.expect("query").get(0);
    connection.close().await.expect("close");
    count
}

async fn sqlite_route_rows(path: &std::path::Path) -> i64 {
    let mut connection =
        sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))
            .expect("sqlite url")
            .connect()
            .await
            .expect("open the per-host SQLite file");
    let count: i64 = sqlx::query("SELECT count(*) FROM notification_routes")
        .fetch_one(&mut connection)
        .await
        .expect("the SQLite store still has its (unused) routes table")
        .get(0);
    connection.close().await.expect("close");
    count
}

fn new_route(scope: OwnerScope, owner: &str, priority: i32) -> NewNotificationRoute {
    NewNotificationRoute {
        owner_scope: scope,
        owner_id: owner.to_string(),
        name: Some(format!("route {owner} {priority}")),
        match_filter: MatchFilter::default(),
        sink_kind: SinkKind::WebUiInbox,
        sink_config: serde_json::json!({"max_unread_badge": 9}),
        priority,
        fanout: FanoutMode::FirstAvailable,
        failover: None,
        enabled: true,
    }
}

/// A store whose routes and inbox are in PostgreSQL and whose queue is in the
/// SQLite file `dir/per-host.sqlite`.
async fn hybrid_store(
    dir: &tempfile::TempDir,
    pg_url: &str,
) -> (NotificationStore, std::path::PathBuf) {
    let path = dir.path().join("per-host.sqlite");
    let store = NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
        .await
        .expect("open the per-host SQLite store")
        .with_postgres_hub_at_url(pg_url)
        .await
        .expect("move the hub state to PostgreSQL");
    assert!(store.routes_in_postgres());
    assert!(store.inbox_in_postgres());
    (store, path)
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_round_trip_in_postgres_and_never_touch_sqlite() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, sqlite_path) = hybrid_store(&dir, &url).await;
    let in_pg = |sql: &'static str| pg_count(&url, sql);

    let created = store
        .create_route("org-1", new_route(OwnerScope::User, "u1", 5))
        .await
        .expect("create");
    assert_eq!(
        in_pg("SELECT count(*) FROM notification_routes").await,
        1,
        "the route is a PostgreSQL row"
    );
    assert_eq!(
        sqlite_route_rows(&sqlite_path).await,
        0,
        "and no SQLite row"
    );

    let fetched = store.get_route("org-1", created.id).await.expect("get");
    assert_eq!(fetched.id, created.id);
    assert_eq!(
        fetched.sink_config,
        serde_json::json!({"max_unread_badge": 9})
    );
    assert_eq!(fetched.priority, 5);
    assert!(fetched.enabled);

    let patched = store
        .update_route(
            "org-1",
            created.id,
            NotificationRoutePatch {
                priority: Some(500),
                enabled: Some(false),
                name: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("patch");
    assert_eq!(
        (patched.priority, patched.enabled, patched.name.clone()),
        (500, false, None)
    );
    assert_eq!(
        in_pg("SELECT count(*) FROM notification_routes WHERE priority = 500 AND NOT enabled AND name IS NULL").await,
        1,
        "the patch is in PostgreSQL"
    );
    assert_eq!(
        store.get_route("org-1", created.id).await.expect("get").priority,
        500
    );
    assert_eq!(sqlite_route_rows(&sqlite_path).await, 0);

    store.delete_route("org-1", created.id).await.expect("delete");
    assert_eq!(in_pg("SELECT count(*) FROM notification_routes").await, 0);
    assert!(matches!(
        store.get_route("org-1", created.id).await,
        Err(StoreError::RouteNotFound(_))
    ));
    assert_eq!(
        sqlite_route_rows(&sqlite_path).await,
        0,
        "SQLite was never written for routing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_are_tenant_scoped_and_filtered_in_postgres() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, _) = hybrid_store(&dir, &url).await;

    let low = store
        .create_route("a", new_route(OwnerScope::User, "u1", 1))
        .await
        .expect("low");
    let high = store
        .create_route("a", new_route(OwnerScope::Tenant, "a", 10))
        .await
        .expect("high");
    let other = store
        .create_route("b", new_route(OwnerScope::User, "u1", 1))
        .await
        .expect("other");

    let all = store.list_routes("a", &ListRoutesFilter::default()).await.expect("list");
    assert_eq!(
        all.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![high.id, low.id],
        "priority desc"
    );
    let users = store
        .list_routes(
            "a",
            &ListRoutesFilter {
                owner_scope: Some(OwnerScope::User),
                owner_id: Some("u1".into()),
                enabled: Some(true),
            },
        )
        .await
        .expect("filtered");
    assert_eq!(users.iter().map(|r| r.id).collect::<Vec<_>>(), vec![low.id]);

    assert!(matches!(
        store.get_route("a", other.id).await,
        Err(StoreError::RouteTenantMismatch(_))
    ));
    assert!(matches!(
        store.delete_route("a", other.id).await,
        Err(StoreError::RouteTenantMismatch(_))
    ));
    assert!(matches!(
        store.update_route("a", other.id, NotificationRoutePatch::default()).await,
        Err(StoreError::RouteTenantMismatch(_))
    ));
    assert_eq!(
        store.list_routes("b", &ListRoutesFilter::default()).await.expect("b").len(),
        1,
        "the other tenant's route survived"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_routing_schema_migrates_once_and_refuses_drift() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    // Two stores opening together, then a reopen, converge on one schema.
    let (first, second) = tokio::join!(hybrid_store(&dir, &url), async {
        let other = tempfile::tempdir().expect("tempdir");
        let result = hybrid_store(&other, &url).await.0;
        (result, other)
    });
    drop((first, second));
    let _again = hybrid_store(&dir, &url).await;
    assert_eq!(
        pg_count(&url, "SELECT count(*) FROM notification_routing_migrations").await,
        migration_count(),
        "each migration is applied exactly once, however many stores start together"
    );

    // A table that lost a column is refused, not recreated.
    let mut connection =
        PgConnectOptions::from_str(&url).expect("url").connect().await.expect("connect");
    sqlx::query("ALTER TABLE notification_routes DROP COLUMN failover")
        .execute(&mut connection)
        .await
        .expect("drift the table");
    connection.close().await.expect("close");
    let path = dir.path().join("per-host.sqlite");
    let refused = NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
        .await
        .expect("open")
        .with_postgres_hub_at_url(&url)
        .await;
    assert!(
        refused.is_err(),
        "a drifted routing table must be refused, not used"
    );
}

async fn sqlite_rows(path: &std::path::Path, table: &str) -> i64 {
    let mut connection =
        sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))
            .expect("sqlite url")
            .connect()
            .await
            .expect("open the per-host SQLite file");
    let count: i64 = sqlx::query(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(&mut connection)
        .await
        .expect("the SQLite store still has its (unused) inbox tables")
        .get(0);
    connection.close().await.expect("close");
    count
}

fn new_notification(user: &str, kind: &str, title: &str) -> NewNotification {
    serde_json::from_value(serde_json::json!({
        "recipient": {"kind": "user", "id": user},
        "kind": kind,
        "urgency": "Medium",
        "source": {"kind": "infrastructure", "component": "postgres_routes-test"},
        "payload": {
            "title": title,
            "body": "body",
            "body_format": "markdown",
            "attachments": [],
            "extras": {}
        },
        "expect_response": true,
        "idempotency_key": null
    }))
    .expect("a valid NewNotification")
}

#[tokio::test(flavor = "multi_thread")]
async fn inbox_round_trips_in_postgres_and_never_touches_sqlite() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, sqlite_path) = hybrid_store(&dir, &url).await;
    let sqlite_empty = || async {
        assert_eq!(sqlite_rows(&sqlite_path, "notifications").await, 0);
        assert_eq!(
            sqlite_rows(&sqlite_path, "notification_deliveries").await,
            0
        );
    };

    let created = store
        .create_notification("org-1", &new_notification("u1", "TaskCompletion", "one"))
        .await
        .expect("create");
    assert_eq!(
        pg_count(&url, "SELECT count(*) FROM notifications").await,
        1
    );
    sqlite_empty().await;

    let delivery = store.create_delivery(created.id, "webui_inbox").await.expect("delivery");
    assert_eq!(
        pg_count(&url, "SELECT count(*) FROM notification_deliveries").await,
        1
    );
    store
        .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
        .await
        .expect("delivering");
    store.set_delivery_external_ref(delivery.id, Some("ref-1")).await.expect("ref");
    store.set_delivery_last_error(delivery.id, Some("boom")).await.expect("error");
    store
        .update_delivery_state(delivery.id, DeliveryState::Delivered, None)
        .await
        .expect("delivered");
    let fetched = store.get_delivery(delivery.id).await.expect("get delivery");
    assert_eq!(fetched.state, DeliveryState::Delivered);
    assert_eq!(
        fetched.attempts, 1,
        "entering Delivering counted one attempt"
    );
    assert_eq!(fetched.external_ref.as_deref(), Some("ref-1"));
    assert_eq!(fetched.last_error.as_deref(), Some("boom"));
    assert!(fetched.delivered_at.is_some() && fetched.last_attempt_at.is_some());
    assert_eq!(
        pg_count(
            &url,
            "SELECT count(*) FROM notification_deliveries WHERE state = 'delivered' AND attempts = 1"
        )
        .await,
        1,
        "the delivery transitions are PostgreSQL updates"
    );
    assert_eq!(
        store.list_deliveries(created.id).await.expect("list").len(),
        1
    );
    sqlite_empty().await;

    // Payload edits: in place and the extras read-modify-write.
    store
        .set_payload_extra("org-1", created.id, "handoff", serde_json::json!({"n": 1}))
        .await
        .expect("extra");
    store
        .set_payload_extra("org-1", created.id, "other", serde_json::json!("x"))
        .await
        .expect("second extra");
    store.remove_payload_extra("org-1", created.id, "other").await.expect("remove");
    let with_extras = store.get_notification("org-1", created.id).await.expect("get").expect("row");
    assert_eq!(
        with_extras.payload.extras,
        serde_json::json!({"handoff": {"n": 1}})
    );
    let mut payload = with_extras.payload.clone();
    payload.title = "renamed".to_string();
    store
        .update_notification_payload("org-1", created.id, &payload)
        .await
        .expect("payload");
    assert_eq!(
        store
            .get_notification("org-1", created.id)
            .await
            .expect("get")
            .expect("row")
            .payload
            .title,
        "renamed"
    );

    // Recipient and state transitions, including the acknowledge flow.
    store
        .set_recipient(
            "org-1",
            created.id,
            &NotificationRecipient::User("u2".to_string()),
        )
        .await
        .expect("reassign");
    assert_eq!(
        pg_count(
            &url,
            "SELECT count(*) FROM notifications WHERE recipient_id = 'u2'"
        )
        .await,
        1
    );
    store
        .update_notification_state("org-1", created.id, NotificationState::AwaitingResponse)
        .await
        .expect("awaiting");
    store
        .acknowledge_notification("org-1", created.id, None, None)
        .await
        .expect("acknowledge");
    assert_eq!(
        store.list_deliveries(created.id).await.expect("list")[0].state,
        DeliveryState::Acknowledged
    );
    assert_eq!(
        store
            .get_notification("org-1", created.id)
            .await
            .expect("get")
            .expect("row")
            .state,
        NotificationState::AwaitingResponse,
        "an acknowledged request still awaits its answer"
    );
    assert!(store.expire_if_open("org-1", created.id).await.expect("expire"));
    assert!(
        !store.expire_if_open("org-1", created.id).await.expect("again"),
        "a terminal notification is left as it is"
    );
    assert!(!store.retract_if_open("org-1", created.id).await.expect("retract"));
    assert_eq!(
        pg_count(
            &url,
            "SELECT count(*) FROM notifications WHERE state = 'expired' AND completed_at IS NOT NULL"
        )
        .await,
        1
    );

    // A missing row keeps the SQLite error shapes.
    assert!(matches!(
        store.get_delivery(uuid::Uuid::now_v7()).await,
        Err(StoreError::DeliveryNotFound(_))
    ));
    assert!(matches!(
        store
            .update_delivery_state(uuid::Uuid::now_v7(), DeliveryState::Delivered, None)
            .await,
        Err(StoreError::DeliveryNotFound(_))
    ));
    assert!(matches!(
        store
            .set_payload_extra("org-1", uuid::Uuid::now_v7(), "k", serde_json::json!(1))
            .await,
        Err(StoreError::NotificationNotFound(_))
    ));

    let retractable = store
        .create_notification("org-1", &new_notification("u1", "TaskCompletion", "two"))
        .await
        .expect("create two");
    store.mark_retracted("org-1", retractable.id).await.expect("retract");
    assert_eq!(
        pg_count(
            &url,
            "SELECT count(*) FROM notifications WHERE state = 'retracted'"
        )
        .await,
        1
    );
    sqlite_empty().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inbox_is_tenant_scoped_and_filtered_in_postgres() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, _) = hybrid_store(&dir, &url).await;
    let user = NotificationRecipient::User("u1".to_string());

    let mut with_key = new_notification("u1", "TaskCompletion", "keyed");
    with_key.idempotency_key = Some("once".to_string());
    let keyed = store.create_notification("a", &with_key).await.expect("keyed");
    let other_kind = store
        .create_notification("a", &new_notification("u1", "TaskFailure", "alert"))
        .await
        .expect("alert");
    let foreign = store
        .create_notification("b", &new_notification("u1", "TaskCompletion", "foreign"))
        .await
        .expect("foreign");
    store
        .update_notification_state("a", other_kind.id, NotificationState::Completed)
        .await
        .expect("complete");

    // The tenant predicate: a tenant sees only its own rows, by id and by list.
    assert!(store.get_notification("a", foreign.id).await.expect("get").is_none());
    assert!(store.get_notification("b", foreign.id).await.expect("get").is_some());
    let all = store
        .list_notifications("a", &user, &ListNotificationsFilters::default())
        .await
        .expect("list");
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|n| n.org_id == "a"));
    // Newest first.
    assert_eq!(all[0].id, other_kind.id);

    let open = store
        .list_notifications(
            "a",
            &user,
            &ListNotificationsFilters {
                open_only: true,
                ..Default::default()
            },
        )
        .await
        .expect("open");
    assert_eq!(
        open.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![keyed.id]
    );
    let limited = store
        .list_notifications(
            "a",
            &user,
            &ListNotificationsFilters {
                limit: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("limited");
    assert_eq!(limited.len(), 1);
    let completed = store
        .list_notifications(
            "a",
            &user,
            &ListNotificationsFilters {
                state: Some(NotificationState::Completed),
                ..Default::default()
            },
        )
        .await
        .expect("by state");
    assert_eq!(
        completed.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![other_kind.id]
    );
    let by_kind = store
        .list_notifications(
            "a",
            &user,
            &ListNotificationsFilters {
                kind: Some(ah_notification_routing::NotificationKindMatcher::AnyOf(
                    vec![ah_notification_routing::NotificationKind::TaskFailure],
                )),
                ..Default::default()
            },
        )
        .await
        .expect("by kind");
    assert_eq!(
        by_kind.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![other_kind.id]
    );

    // The idempotency key is unique per tenant and findable.
    assert_eq!(
        store.find_by_idempotency_key("a", "once").await.expect("find").map(|n| n.id),
        Some(keyed.id)
    );
    assert!(store.find_by_idempotency_key("b", "once").await.expect("find").is_none());
    let mut duplicate = new_notification("u2", "TaskCompletion", "dup");
    duplicate.idempotency_key = Some("once".to_string());
    assert!(
        store.create_notification("a", &duplicate).await.is_err(),
        "the per-tenant unique index refuses a second item under the same key"
    );
    duplicate.idempotency_key = Some("once".to_string());
    store
        .create_notification("b", &duplicate)
        .await
        .expect("another tenant may reuse a key");

    // Level-triggered lookup by correlation finds only the live item.
    let mut correlated = new_notification("u1", "TaskCompletion", "corr");
    correlated.correlation_id = Some("c-1".to_string());
    let live = store.create_notification("a", &correlated).await.expect("corr");
    assert_eq!(
        store.find_live_by_correlation("a", "c-1").await.expect("find").map(|n| n.id),
        Some(live.id)
    );
    assert!(store.find_live_by_correlation("b", "c-1").await.expect("find").is_none());
    store
        .update_notification_state("a", live.id, NotificationState::Completed)
        .await
        .expect("complete");
    assert!(store.find_live_by_correlation("a", "c-1").await.expect("find").is_none());

    // Another tenant's update does not touch the row.
    store
        .update_notification_state("b", keyed.id, NotificationState::Failed)
        .await
        .expect("a no-op for the wrong tenant");
    assert_eq!(
        store.get_notification("a", keyed.id).await.expect("get").expect("row").state,
        NotificationState::Pending
    );

    // The reaper's candidate query: only in-flight rows past their expiry.
    let mut expiring = new_notification("u1", "TaskCompletion", "expiring");
    expiring.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(5));
    let due = store.create_notification("a", &expiring).await.expect("expiring");
    let candidates = store.expirable_notifications(chrono::Utc::now()).await.expect("candidates");
    assert_eq!(candidates, vec![(due.id.to_string(), "a".to_string())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_inbox_schema_refuses_drift() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = hybrid_store(&dir, &url).await;
    assert_eq!(
        pg_count(
            &url,
            "SELECT max(version)::bigint FROM notification_routing_migrations"
        )
        .await,
        migration_count(),
        "every migration in pg-migrations/ is recorded"
    );
    let mut connection =
        PgConnectOptions::from_str(&url).expect("url").connect().await.expect("connect");
    sqlx::query("ALTER TABLE notification_deliveries DROP COLUMN external_ref")
        .execute(&mut connection)
        .await
        .expect("drift the table");
    connection.close().await.expect("close");
    let path = dir.path().join("per-host.sqlite");
    let refused = NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
        .await
        .expect("open")
        .with_postgres_hub_at_url(&url)
        .await;
    assert!(
        refused.is_err(),
        "a drifted inbox table must be refused, not used"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_notifications_table_drift_and_a_newer_schema_are_refused() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = hybrid_store(&dir, &url).await;
    let path = dir.path().join("per-host.sqlite");
    let reopen = || async {
        NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
            .await
            .expect("open")
            .with_postgres_hub_at_url(&url)
            .await
    };
    let mut connection =
        PgConnectOptions::from_str(&url).expect("url").connect().await.expect("connect");

    // A schema written by a newer build is refused rather than used.
    sqlx::query(
        "INSERT INTO notification_routing_migrations (version, applied_at) VALUES (99, 'x')",
    )
    .execute(&mut connection)
    .await
    .expect("record a newer version");
    let newer = reopen().await;
    assert!(
        matches!(&newer, Err(error) if error.to_string().contains("newer build")),
        "a schema newer than this binary must be refused"
    );
    sqlx::query("DELETE FROM notification_routing_migrations WHERE version = 99")
        .execute(&mut connection)
        .await
        .expect("forget it");
    assert!(reopen().await.is_ok(), "the undrifted schema opens again");

    // The third table: `notifications` that lost a column is refused.
    sqlx::query("ALTER TABLE notifications DROP COLUMN trust")
        .execute(&mut connection)
        .await
        .expect("drift the table");
    connection.close().await.expect("close");
    assert!(
        reopen().await.is_err(),
        "a drifted notifications table must be refused, not used"
    );
}

/// Notification-Routing A.10: the push subscriptions, escalations and reach
/// preferences are hub state, so in the single-owner PostgreSQL mode they
/// live in PostgreSQL and the SQLite file's copies stay empty.
#[tokio::test(flavor = "multi_thread")]
async fn reach_order_and_push_tables_round_trip_in_postgres() {
    let (_db, url) = fresh_database().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, sqlite_path) = hybrid_store(&dir, &url).await;

    let new = NewPushSubscription {
        user_id: "alice".into(),
        device_id: "phone".into(),
        device_label: Some("Phone".into()),
        platform: "android".into(),
        provider: "webpush".into(),
        endpoint: "https://push.example.net/a".into(),
        p256dh: "key".into(),
        auth_secret: "auth".into(),
    };
    let PushRegistration::Created(sub) =
        store.register_push_subscription("o1", &new).await.unwrap()
    else {
        panic!("first registration creates");
    };
    assert!(matches!(
        store.register_push_subscription("o1", &new).await.unwrap(),
        PushRegistration::Existing(s) if s.id == sub.id
    ));
    let bob = NewPushSubscription {
        user_id: "bob".into(),
        ..new.clone()
    };
    assert_eq!(
        store.register_push_subscription("o1", &bob).await.unwrap(),
        PushRegistration::OwnedByAnotherUser
    );
    store.record_push_outcome("o1", sub.id, Ok(())).await.unwrap();
    let listed = store.list_push_subscriptions("o1", "alice").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].last_success_at.is_some());
    assert!(
        store.list_push_subscriptions("o2", "alice").await.unwrap().is_empty(),
        "org-scoped"
    );

    let notif = store
        .create_notification("o1", &new_notification("alice", "FeedbackRequest", "t"))
        .await
        .unwrap();
    let row = EscalationRow {
        notification_id: notif.id,
        org_id: "o1".into(),
        route_id: None,
        target_index: 2,
        deadline: chrono::Utc::now() - chrono::Duration::seconds(1),
        escalations: 0,
    };
    store.put_escalation(&row).await.unwrap();
    let due = store.due_escalations(chrono::Utc::now()).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].target_index, 2);
    store.delete_escalation("o1", notif.id).await.unwrap();
    assert!(store.get_escalation("o1", notif.id).await.unwrap().is_none());

    let order = serde_json::json!(["channel:telegram", "push"]);
    store.set_reach_preference("o1", "alice", &order).await.unwrap();
    assert_eq!(
        store.get_reach_preference("o1", "alice").await.unwrap(),
        Some(order)
    );
    assert!(store.delete_push_subscription("o1", Some("alice"), sub.id).await.unwrap());

    // Nothing of it reached the per-host SQLite file.
    let sqlite = sqlx::SqlitePool::connect(&format!("sqlite:{}", sqlite_path.display()))
        .await
        .unwrap();
    for table in [
        "push_subscriptions",
        "notification_escalations",
        "notification_preferences",
    ] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&sqlite)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table} stays empty in SQLite");
    }
}
