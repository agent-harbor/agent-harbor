// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox on PostgreSQL: the `notifications` and `notification_deliveries`
//! tables of the single-owner PostgreSQL deployment mode.
//!
//! `specs/One-Click-Cloud-Launchers.md` § "Single-owner PostgreSQL mode" and
//! `specs/Notification-Routing.md` § "Storage by deployment profile" put the inbox
//! in the hub's PostgreSQL next to the routing store: it is hub state (what the
//! hub told its owner, and what the owner answered), not a description of one
//! machine. The agent-notification queue is the contrast: per-machine state that
//! stays in the local SQLite file, and nothing flows from it into these tables
//! (the router writes the inbox directly when a notification is published; the
//! queue is written by the agent-session sink as one of that notification's
//! deliveries).
//!
//! Each function is the PostgreSQL half of the same-named
//! [`NotificationStore`](crate::store::NotificationStore) method; the SQLite half
//! is in `store.rs`. The statements are the same statements with PostgreSQL
//! placeholders (`$n`) and types, and every query that SQLite scopes by tenant
//! carries the same mandatory `org_id` predicate. The schema is
//! `pg-migrations/0002_notification_inbox.sql`, applied by
//! [`crate::postgres_routes::migrate`].

use crate::model::{
    Delivery, DeliveryId, DeliveryState, Notification, NotificationId, NotificationKindMatcher,
    NotificationPayload, NotificationRecipient, NotificationState, ResponsePayload,
};
use crate::store::{
    DEFAULT_LIST_LIMIT, ListNotificationsFilters, RawDelivery, RawNotification, StoreError,
    TERMINAL_NOTIFICATION_STATES, kind_matcher_matches, notification_kind_as_str, urgency_as_str,
};
use chrono::{DateTime, Utc};
use sqlx::Row;
use sqlx::postgres::{PgPool, PgRow};

fn notification_from_row(row: &PgRow) -> Result<Notification, StoreError> {
    RawNotification {
        id: row.get("id"),
        org_id: row.get("org_id"),
        recipient_kind: row.get("recipient_kind"),
        recipient_id: row.get("recipient_id"),
        kind: row.get("kind"),
        urgency: row.get("urgency"),
        source_kind: row.get("source_kind"),
        source_ref: row.get("source_ref"),
        payload: row.get("payload"),
        expect_response: row.get("expect_response"),
        response_schema: row.get("response_schema"),
        state: row.get("state"),
        correlation_id: row.get("correlation_id"),
        idempotency_key: row.get("idempotency_key"),
        trust: row.get("trust"),
        created_at: row.get("created_at"),
        expires_at: row.get("expires_at"),
        completed_at: row.get("completed_at"),
    }
    .into_notification()
}

fn delivery_from_row(row: &PgRow) -> Result<Delivery, StoreError> {
    RawDelivery {
        id: row.get("id"),
        notification_id: row.get("notification_id"),
        sink_id: row.get("sink_id"),
        state: row.get("state"),
        attempts: row.get("attempts"),
        last_attempt_at: row.get("last_attempt_at"),
        last_error: row.get("last_error"),
        external_ref: row.get("external_ref"),
        delivered_at: row.get("delivered_at"),
        responded_at: row.get("responded_at"),
        response_payload: row.get("response_payload"),
    }
    .into_delivery()
}

/// The states no transition leaves, as the literal list the SQL `NOT IN` uses.
/// The values are the enum's own strings, never caller input.
fn terminal_states_sql() -> String {
    ["completed", "failed", "expired", "retracted"]
        .iter()
        .map(|state| format!("'{state}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) async fn insert_notification(
    pool: &PgPool,
    notif: &Notification,
) -> Result<(), StoreError> {
    let payload_blob = serde_json::to_vec(&notif.payload)
        .map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
    let response_schema_blob = match &notif.response_schema {
        Some(s) => {
            Some(serde_json::to_vec(s).map_err(|e| StoreError::Blob(format!("schema: {e}")))?)
        }
        None => None,
    };
    sqlx::query(
        r#"
        INSERT INTO notifications (
            id, org_id, recipient_kind, recipient_id,
            kind, urgency, source_kind, source_ref,
            payload, expect_response, response_schema,
            state, correlation_id, idempotency_key,
            created_at, expires_at, completed_at, trust
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18
        )
        "#,
    )
    .bind(notif.id.to_string())
    .bind(&notif.org_id)
    .bind(notif.recipient.kind_str())
    .bind(notif.recipient.id_str())
    .bind(notification_kind_as_str(notif.kind))
    .bind(urgency_as_str(notif.urgency))
    .bind(notif.source.kind_str())
    .bind(notif.source.ref_str())
    .bind(&payload_blob)
    .bind(notif.expect_response)
    .bind(response_schema_blob.as_deref())
    .bind(notif.state.as_str())
    .bind(&notif.correlation_id)
    .bind(&notif.idempotency_key)
    .bind(notif.created_at.to_rfc3339())
    .bind(notif.expires_at.map(|t| t.to_rfc3339()))
    .bind(notif.completed_at.map(|t| t.to_rfc3339()))
    .bind(notif.trust.as_str())
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn get_notification(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
) -> Result<Option<Notification>, StoreError> {
    let row = sqlx::query("SELECT * FROM notifications WHERE id = $1 AND org_id = $2")
        .bind(id.to_string())
        .bind(org_id)
        .fetch_optional(pool)
        .await?;
    row.as_ref().map(notification_from_row).transpose()
}

pub(crate) async fn list_notifications(
    pool: &PgPool,
    org_id: &str,
    recipient: &NotificationRecipient,
    filters: &ListNotificationsFilters,
) -> Result<Vec<Notification>, StoreError> {
    let mut next = 4;
    let mut placeholder = || {
        let current = next;
        next += 1;
        format!("${current}")
    };
    let (recipient_op, recipient_id) = crate::store::recipient_id_match(recipient, filters);
    let mut sql = format!(
        "SELECT * FROM notifications \
         WHERE org_id = $1 AND recipient_kind = $2 AND recipient_id {}",
        recipient_op.replace("{}", "$3")
    );
    if filters.since.is_some() {
        sql.push_str(&format!(" AND created_at >= {}", placeholder()));
    }
    if filters.until.is_some() {
        sql.push_str(&format!(" AND created_at < {}", placeholder()));
    }
    if filters.state.is_some() {
        sql.push_str(&format!(" AND state = {}", placeholder()));
    }
    if filters.open_only {
        let terminal: Vec<String> = TERMINAL_NOTIFICATION_STATES
            .iter()
            .map(|state| format!("'{}'", state.as_str()))
            .collect();
        sql.push_str(" AND state NOT IN (");
        sql.push_str(&terminal.join(", "));
        sql.push(')');
    }
    // As on SQLite, the kind matcher is applied in SQL before the row limit.
    let kind_binds: Vec<&'static str> = match &filters.kind {
        Some(NotificationKindMatcher::AnyOf(kinds) | NotificationKindMatcher::NoneOf(kinds)) => {
            kinds.iter().map(|kind| notification_kind_as_str(*kind)).collect()
        }
        None => Vec::new(),
    };
    let kind_placeholders = |placeholder: &mut dyn FnMut() -> String| -> String {
        kind_binds.iter().map(|_| placeholder()).collect::<Vec<_>>().join(", ")
    };
    match &filters.kind {
        Some(NotificationKindMatcher::AnyOf(kinds)) if kinds.is_empty() => {
            sql.push_str(" AND false");
        }
        Some(NotificationKindMatcher::AnyOf(_)) => {
            sql.push_str(&format!(
                " AND kind IN ({})",
                kind_placeholders(&mut placeholder)
            ));
        }
        Some(NotificationKindMatcher::NoneOf(kinds)) if !kinds.is_empty() => {
            sql.push_str(&format!(
                " AND kind NOT IN ({})",
                kind_placeholders(&mut placeholder)
            ));
        }
        Some(NotificationKindMatcher::NoneOf(_)) | None => {}
    }
    sql.push_str(&format!(
        " ORDER BY created_at DESC LIMIT {}",
        placeholder()
    ));

    let mut query = sqlx::query(&sql)
        .bind(org_id)
        .bind(recipient.kind_str().to_string())
        .bind(recipient_id);
    if let Some(since) = filters.since {
        query = query.bind(since.to_rfc3339());
    }
    if let Some(until) = filters.until {
        query = query.bind(until.to_rfc3339());
    }
    if let Some(state) = filters.state {
        query = query.bind(state.as_str());
    }
    for kind in &kind_binds {
        query = query.bind(*kind);
    }
    query = query.bind(i64::from(filters.limit.unwrap_or(DEFAULT_LIST_LIMIT)));
    let rows = query.fetch_all(pool).await?;
    let mut out: Vec<Notification> =
        rows.iter().map(notification_from_row).collect::<Result<_, _>>()?;
    if let Some(matcher) = &filters.kind {
        out.retain(|n| kind_matcher_matches(matcher, n.kind));
    }
    Ok(out)
}

pub(crate) async fn insert_delivery(pool: &PgPool, delivery: &Delivery) -> Result<(), StoreError> {
    sqlx::query(
        r#"
        INSERT INTO notification_deliveries (
            id, notification_id, sink_id, state, attempts,
            last_attempt_at, last_error, external_ref,
            delivered_at, responded_at, response_payload
        ) VALUES ($1, $2, $3, $4, $5, NULL, NULL, NULL, NULL, NULL, NULL)
        "#,
    )
    .bind(delivery.id.to_string())
    .bind(delivery.notification_id.to_string())
    .bind(&delivery.sink_id)
    .bind(delivery.state.as_str())
    .bind(i64::from(delivery.attempts))
    .execute(pool)
    .await?;
    Ok(())
}

/// The PostgreSQL half of `NotificationStore::update_delivery_state`: the same
/// derivation of `attempts`, `delivered_at`, `responded_at` and the response
/// blob, with the row locked for the read-modify-write.
pub(crate) async fn update_delivery_state(
    pool: &PgPool,
    delivery_id: DeliveryId,
    new_state: DeliveryState,
    response: Option<&ResponsePayload>,
) -> Result<(), StoreError> {
    let now = Utc::now();
    let mut tx = pool.begin().await?;
    let row = sqlx::query("SELECT * FROM notification_deliveries WHERE id = $1 FOR UPDATE")
        .bind(delivery_id.to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::DeliveryNotFound(delivery_id))?;
    let attempts: i64 = row.get("attempts");
    let prev_state_str: String = row.get("state");
    let prev_state =
        DeliveryState::from_str_db(&prev_state_str).ok_or_else(|| StoreError::UnknownEnum {
            column: "notification_deliveries.state",
            value: prev_state_str.clone(),
        })?;
    let bump_attempts = matches!(new_state, DeliveryState::Delivering)
        && !matches!(prev_state, DeliveryState::Delivering);
    let new_attempts = if bump_attempts {
        attempts + 1
    } else {
        attempts
    };
    let delivered_at: Option<String> = match new_state {
        DeliveryState::Delivered | DeliveryState::Acknowledged | DeliveryState::Responded => {
            let prev: Option<String> = row.get("delivered_at");
            Some(prev.unwrap_or_else(|| now.to_rfc3339()))
        }
        _ => row.get("delivered_at"),
    };
    let responded_at: Option<String> = match new_state {
        DeliveryState::Responded | DeliveryState::Acknowledged => Some(now.to_rfc3339()),
        _ => row.get("responded_at"),
    };
    let response_blob: Option<Vec<u8>> = match (new_state, response) {
        (DeliveryState::Responded, Some(payload)) => Some(
            serde_json::to_vec(payload).map_err(|e| StoreError::Blob(format!("response: {e}")))?,
        ),
        _ => row.get("response_payload"),
    };
    sqlx::query(
        r#"
        UPDATE notification_deliveries
        SET state = $1, attempts = $2, last_attempt_at = $3,
            delivered_at = $4, responded_at = $5, response_payload = $6
        WHERE id = $7
        "#,
    )
    .bind(new_state.as_str())
    .bind(new_attempts)
    .bind(now.to_rfc3339())
    .bind(delivered_at)
    .bind(responded_at)
    .bind(response_blob)
    .bind(delivery_id.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn set_delivery_external_ref(
    pool: &PgPool,
    delivery_id: DeliveryId,
    external_ref: Option<&str>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE notification_deliveries SET external_ref = $1 WHERE id = $2")
        .bind(external_ref)
        .bind(delivery_id.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

pub(crate) async fn set_delivery_last_error(
    pool: &PgPool,
    delivery_id: DeliveryId,
    error: Option<&str>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE notification_deliveries SET last_error = $1 WHERE id = $2")
        .bind(error)
        .bind(delivery_id.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

pub(crate) async fn set_recipient(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
    recipient: &NotificationRecipient,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE notifications SET recipient_kind = $1, recipient_id = $2 \
         WHERE id = $3 AND org_id = $4",
    )
    .bind(recipient.kind_str())
    .bind(recipient.id_str())
    .bind(id.to_string())
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn update_notification_state(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
    new_state: NotificationState,
) -> Result<(), StoreError> {
    let completed_at = match new_state {
        NotificationState::Completed | NotificationState::Failed | NotificationState::Expired => {
            Some(Utc::now().to_rfc3339())
        }
        _ => None,
    };
    sqlx::query(
        "UPDATE notifications SET state = $1, completed_at = COALESCE(completed_at, $2) \
         WHERE id = $3 AND org_id = $4",
    )
    .bind(new_state.as_str())
    .bind(completed_at)
    .bind(id.to_string())
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn find_live_by_correlation(
    pool: &PgPool,
    org_id: &str,
    correlation_id: &str,
) -> Result<Option<Notification>, StoreError> {
    let rows = sqlx::query(
        "SELECT * FROM notifications WHERE org_id = $1 AND correlation_id = $2 \
         ORDER BY created_at DESC",
    )
    .bind(org_id)
    .bind(correlation_id)
    .fetch_all(pool)
    .await?;
    for row in &rows {
        let notif = notification_from_row(row)?;
        if !notif.state.is_terminal() {
            return Ok(Some(notif));
        }
    }
    Ok(None)
}

pub(crate) async fn find_by_idempotency_key(
    pool: &PgPool,
    org_id: &str,
    idempotency_key: &str,
) -> Result<Option<Notification>, StoreError> {
    let row = sqlx::query(
        "SELECT * FROM notifications WHERE org_id = $1 AND idempotency_key = $2 LIMIT 1",
    )
    .bind(org_id)
    .bind(idempotency_key)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(notification_from_row).transpose()
}

pub(crate) async fn update_notification_payload(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
    payload: &NotificationPayload,
) -> Result<(), StoreError> {
    let payload_blob =
        serde_json::to_vec(payload).map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
    sqlx::query(&format!(
        "UPDATE notifications SET payload = $1 WHERE id = $2 AND org_id = $3 \
         AND state NOT IN ({})",
        terminal_states_sql()
    ))
    .bind(&payload_blob)
    .bind(id.to_string())
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Move an open notification to `state` (`expired` or `retracted`); a
/// notification already terminal is left as it is. Whether this call moved it.
pub(crate) async fn close_if_open(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
    state: NotificationState,
) -> Result<bool, StoreError> {
    let done = sqlx::query(&format!(
        "UPDATE notifications SET state = $1, completed_at = COALESCE(completed_at, $2) \
         WHERE id = $3 AND org_id = $4 AND state NOT IN ({})",
        terminal_states_sql()
    ))
    .bind(state.as_str())
    .bind(Utc::now().to_rfc3339())
    .bind(id.to_string())
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

pub(crate) async fn mark_retracted(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE notifications SET state = 'retracted', completed_at = COALESCE(completed_at, $1) \
         WHERE id = $2 AND org_id = $3",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(id.to_string())
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Read-modify-write of one notification's `payload.extras` under a row lock
/// (the PostgreSQL counterpart of SQLite's immediate transaction), so two
/// writers of different keys never lose each other's update.
pub(crate) async fn update_payload_extras(
    pool: &PgPool,
    org_id: &str,
    id: NotificationId,
    update: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    let row =
        sqlx::query("SELECT payload FROM notifications WHERE id = $1 AND org_id = $2 FOR UPDATE")
            .bind(id.to_string())
            .bind(org_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotificationNotFound(id))?;
    let blob: Vec<u8> = row.try_get("payload")?;
    let mut payload: NotificationPayload =
        serde_json::from_slice(&blob).map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
    if !payload.extras.is_object() {
        payload.extras = serde_json::Value::Object(serde_json::Map::new());
    }
    if let Some(extras) = payload.extras.as_object_mut() {
        update(extras);
    }
    let blob =
        serde_json::to_vec(&payload).map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
    sqlx::query("UPDATE notifications SET payload = $1 WHERE id = $2 AND org_id = $3")
        .bind(&blob)
        .bind(id.to_string())
        .bind(org_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn list_deliveries(
    pool: &PgPool,
    notification_id: NotificationId,
) -> Result<Vec<Delivery>, StoreError> {
    let rows = sqlx::query(
        "SELECT * FROM notification_deliveries WHERE notification_id = $1 ORDER BY id ASC",
    )
    .bind(notification_id.to_string())
    .fetch_all(pool)
    .await?;
    rows.iter().map(delivery_from_row).collect()
}

pub(crate) async fn get_delivery(
    pool: &PgPool,
    id: DeliveryId,
) -> Result<Option<Delivery>, StoreError> {
    let row = sqlx::query("SELECT * FROM notification_deliveries WHERE id = $1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await?;
    row.as_ref().map(delivery_from_row).transpose()
}

/// `(id, org_id)` of every notification still in flight whose `expires_at` is
/// before `now`, for the TTL reaper.
pub(crate) async fn expirable_notifications(
    pool: &PgPool,
    now: DateTime<Utc>,
) -> Result<Vec<(String, String)>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, org_id FROM notifications \
         WHERE expires_at IS NOT NULL AND expires_at < $1 \
           AND state IN ('pending', 'routing', 'delivering', 'awaiting_response')",
    )
    .bind(now.to_rfc3339())
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(|row| (row.get("id"), row.get("org_id"))).collect())
}

/// The distinct `recipient_id`s of `org_id`'s session notifications of
/// `kind` created at or after `since`
/// (`NotificationStore::digest_references_since`).
pub(crate) async fn session_recipient_ids_since(
    pool: &PgPool,
    org_id: &str,
    kind: &str,
    since: DateTime<Utc>,
) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT recipient_id FROM notifications \
         WHERE org_id = $1 AND recipient_kind = 'session' AND kind = $2 \
           AND created_at >= $3",
    )
    .bind(org_id)
    .bind(kind)
    .bind(since.to_rfc3339())
    .fetch_all(pool)
    .await?)
}

/// A cheap reachability probe for `WebUiInboxSink::is_available`.
pub(crate) async fn is_reachable(pool: &PgPool) -> bool {
    sqlx::query("SELECT 1").fetch_optional(pool).await.is_ok()
}
