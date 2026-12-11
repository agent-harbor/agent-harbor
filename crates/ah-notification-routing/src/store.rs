// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! sqlx-backed persistence layer for the Notification Routing subsystem.
//!
//! Owns CRUD for the `notification_routes` table (the full A.1
//! deliverable) plus stubbed placeholders for the `notifications` /
//! `notification_deliveries` tables (those land in A.2+).  The migration
//! that creates all three tables ships with this crate (see
//! `migrations/0001_notifications.sql`).
//!
//! Tenant scoping is enforced at the store layer: every list / get /
//! update / delete query has a mandatory `org_id` predicate.  Callers
//! pass the tenant id from the request's auth context.
//!
//! **BLOB serialization deviation from spec.** The original spec text
//! ("Notification-Routing.md", §"Database Schema") says BLOB columns
//! (`match_filter`, `sink_config`, `failover`, `payload`,
//! `response_schema`) are postcard-encoded.  That doesn't work for the
//! `sink_config` / `payload.extras` / `response_schema` columns because
//! their concrete Rust type is `serde_json::Value`, which postcard
//! fundamentally can't handle (postcard is a non-self-describing
//! schema-required format; `Value` requires `serialize_any`).  The
//! `match_filter` shape also contains adjacently-tagged enums via
//! `serde(tag = "kind", content = "...")`, which postcard rejects.
//!
//! Rather than ship a mixed JSON/postcard scheme that would force
//! readers to dispatch on the column, we use **JSON bytes** uniformly
//! for every BLOB column.  This costs a few extra bytes of storage but
//! keeps every blob round-trippable through `serde_json` (which the
//! REST handlers already use at the edge — so no second codec to keep
//! in sync).  Concretely the BLOB columns hold UTF-8 JSON bytes, not
//! postcard frames.  The on-disk format is still tagged via the column
//! type (BLOB) and stable; future milestones can migrate to a more
//! compact format if it becomes a bottleneck.

use crate::model::{
    Delivery, DeliveryId, DeliveryState, FailoverChain, FanoutMode, MatchFilter, NewNotification,
    NewNotificationRoute, Notification, NotificationId, NotificationKind, NotificationKindMatcher,
    NotificationPayload, NotificationRecipient, NotificationRoute, NotificationRoutePatch,
    NotificationSource, NotificationState, OwnerScope, ResponsePayload, RouteId, SinkKind, Trust,
    Urgency,
};
use crate::state_machine::{delivery_state_may_change, is_terminal_delivery};
use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{ConnectOptions as _, Row, Sqlite, SqlitePool, Transaction};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use uuid::Uuid;

/// Errors returned by [`NotificationStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The requested route was not found, or was found but belongs to
    /// another tenant (we don't disclose which one).
    #[error("notification route {0} not found")]
    RouteNotFound(RouteId),
    /// Attempted to operate on a route whose tenant doesn't match the
    /// caller's tenant context.  Surfaced separately so the handler can
    /// map it to 403 (vs 404 for "doesn't exist").
    #[error("notification route {0} is owned by another tenant")]
    RouteTenantMismatch(RouteId),
    /// JSON (de)serialization of a BLOB column failed.  Should only
    /// happen if a row was written by an incompatible binary or hand-
    /// edited.
    #[error("blob (de)serialization failed: {0}")]
    Blob(String),
    /// The `sink_kind` stored on disk is not a known variant — the row
    /// was likely written by a newer binary.
    #[error("unknown sink_kind in DB: {0}")]
    UnknownSinkKind(String),
    /// The `fanout` stored on disk is not a known variant.
    #[error("unknown fanout in DB: {0}")]
    UnknownFanout(String),
    /// The `owner_scope` stored on disk is not a known variant.
    #[error("unknown owner_scope in DB: {0}")]
    UnknownOwnerScope(String),
    /// The requested notification was not found.  Surfaced as 404 by
    /// the handler.
    #[error("notification {0} not found")]
    NotificationNotFound(NotificationId),
    /// The requested delivery was not found.
    #[error("delivery {0} not found")]
    DeliveryNotFound(DeliveryId),
    /// A column held an unknown enum discriminator (state, kind,
    /// urgency, source_kind, recipient_kind).
    #[error("unknown enum discriminator in column {column}: {value}")]
    UnknownEnum { column: &'static str, value: String },
    /// A source token of that name is already issued in the organization.
    #[error("a source token named {0:?} is already issued")]
    SourceTokenNameTaken(String),
    /// Bubbled up from sqlx.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// What [`NotificationStore::update_delivery_state`], a compare-and-set,
/// did to the delivery.
///
/// A refusal is not an error: it is how a writer that read the delivery before
/// another writer made it terminal learns that it lost (the router finishing a
/// delivery its recipient acknowledged meanwhile, or the reaper expiring a
/// delivery that was just answered). The state that refused the move is the
/// one to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryTransition {
    /// The delivery was in a state the move is allowed from, and is now in
    /// the new state.
    Applied,
    /// The delivery is in `current`, a terminal state the move is not allowed
    /// from (`crate::state_machine::delivery_state_may_change`), and nothing
    /// was written.
    Refused {
        /// The state the delivery is in.
        current: DeliveryState,
    },
}

/// The values one compare-and-set of a delivery's state writes, derived from
/// the new state alone, so that each backend applies the move in a single
/// `UPDATE` against the row as it is when the statement runs: no value is read
/// first and written back, so a concurrent writer is never overwritten with a
/// stale row. Both backends bind these into the same statement (SQLite in
/// [`NotificationStore::update_delivery_state`], PostgreSQL in
/// `postgres_inbox::update_delivery_state`):
///
/// ```sql
/// SET state = <new state>,
///     attempts = attempts + CASE WHEN state = 'delivering' THEN 0 ELSE <attempts_bump> END,
///     last_attempt_at = <now>,
///     delivered_at = COALESCE(delivered_at, <delivered_at>),
///     responded_at = COALESCE(<responded_at>, responded_at),
///     response_payload = COALESCE(<response_blob>, response_payload)
/// WHERE id = <delivery> AND state IN (<allowed_from_sql>)
/// ```
///
/// Every `SET` expression reads the row's values from before the update, in
/// both SQLite and PostgreSQL, so `attempts` counts an entry into
/// `delivering` from another state only, as before.
pub(crate) struct DeliveryStateChange {
    /// `1` when the move is into `delivering`, else `0`.
    pub(crate) attempts_bump: i64,
    /// The time of the move, RFC 3339: the new `last_attempt_at`.
    pub(crate) now: String,
    /// `now` for a move into `delivered`, `acknowledged` or `responded`: kept
    /// only when the row has no `delivered_at` yet.
    pub(crate) delivered_at: Option<String>,
    /// `now` for a move into `acknowledged` or `responded`: it replaces the
    /// row's `responded_at`.
    pub(crate) responded_at: Option<String>,
    /// The JSON bytes of the response, for a move into `responded` that
    /// carries one: it replaces the row's `response_payload`.
    pub(crate) response_blob: Option<Vec<u8>>,
    /// The states the move is allowed from, as the SQL list the
    /// `state IN (...)` predicate uses. The values are the enum's own
    /// strings, never caller input.
    pub(crate) allowed_from_sql: String,
}

impl DeliveryStateChange {
    pub(crate) fn new(
        new_state: DeliveryState,
        response: Option<&ResponsePayload>,
    ) -> Result<Self, StoreError> {
        let now = Utc::now().to_rfc3339();
        let delivered_at = matches!(
            new_state,
            DeliveryState::Delivered | DeliveryState::Acknowledged | DeliveryState::Responded
        )
        .then(|| now.clone());
        let responded_at = matches!(
            new_state,
            DeliveryState::Acknowledged | DeliveryState::Responded
        )
        .then(|| now.clone());
        let response_blob = match (new_state, response) {
            (DeliveryState::Responded, Some(payload)) => Some(
                serde_json::to_vec(payload)
                    .map_err(|e| StoreError::Blob(format!("response: {e}")))?,
            ),
            _ => None,
        };
        let allowed_from_sql = crate::state_machine::delivery_states_that_may_change_to(new_state)
            .iter()
            .map(|state| format!("'{}'", state.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Self {
            attempts_bump: i64::from(new_state == DeliveryState::Delivering),
            now,
            delivered_at,
            responded_at,
            response_blob,
            allowed_from_sql,
        })
    }

    /// The outcome of an `UPDATE` that wrote no row, from the delivery's state
    /// read afterwards: missing, or in a state the move is not allowed from.
    pub(crate) fn refused(
        delivery_id: DeliveryId,
        current: Option<String>,
    ) -> Result<DeliveryTransition, StoreError> {
        let current = current.ok_or(StoreError::DeliveryNotFound(delivery_id))?;
        let current =
            DeliveryState::from_str_db(&current).ok_or_else(|| StoreError::UnknownEnum {
                column: "notification_deliveries.state",
                value: current.clone(),
            })?;
        Ok(DeliveryTransition::Refused { current })
    }
}

/// Filters for [`NotificationStore::list_routes`].
#[derive(Debug, Clone, Default)]
pub struct ListRoutesFilter {
    /// Restrict to one [`OwnerScope`].
    pub owner_scope: Option<OwnerScope>,
    /// Restrict to one owner id (paired with `owner_scope` for
    /// per-user/per-tenant queries).
    pub owner_id: Option<String>,
    /// Restrict to `enabled` (true) or `disabled` (false) routes; `None`
    /// returns both.
    pub enabled: Option<bool>,
}

/// Filters for [`NotificationStore::list_notifications`].  All fields
/// are optional; `None` means "don't restrict on this column".
///
/// Mirrors the query params on `GET /api/v1/notifications`:
///   `since`, `until`, `state`, `kind`, `limit`.
#[derive(Debug, Clone, Default)]
pub struct ListNotificationsFilters {
    /// Inclusive lower bound on `created_at`.
    pub since: Option<DateTime<Utc>>,
    /// Exclusive upper bound on `created_at`.
    pub until: Option<DateTime<Utc>>,
    /// Restrict to one [`NotificationState`].
    pub state: Option<NotificationState>,
    /// Only notifications still open (not in a terminal state,
    /// [`NotificationState::is_terminal`]). Applied before the row limit, so
    /// a page of answered rows never hides an open one.
    pub open_only: bool,
    /// Restrict to a set of [`NotificationKind`] discriminators.  The
    /// matcher's `NoneOf` variant inverts the selection.
    pub kind: Option<NotificationKindMatcher>,
    /// Maximum number of rows to return.  When `None`, the store
    /// returns up to [`DEFAULT_LIST_LIMIT`] rows (so unbounded listings
    /// don't blow up the inbox UI).
    pub limit: Option<u32>,
    /// For a [`NotificationRecipient::Session`] recipient: match every
    /// session its reference was resolved to, not only the recipient's own
    /// `session_id`, so the digests of a responsibility published before its
    /// holder was relaunched are listed with the later ones
    /// (Agent-Notification-Channel.md ANC-AREQ3). Ignored for other
    /// recipients.
    pub any_session_of_reference: bool,
}

/// The `recipient_id` comparison operator `list_notifications` uses, and the
/// value bound to it: equality with the recipient's `id_str`, or, for a
/// session recipient under
/// [`ListNotificationsFilters::any_session_of_reference`], a `LIKE` on
/// `%/<reference>` (`id_str` is `<session id>/<reference>` and a session id
/// holds no `/`). The same text in SQLite and PostgreSQL.
pub(crate) fn recipient_id_match(
    recipient: &NotificationRecipient,
    filters: &ListNotificationsFilters,
) -> (&'static str, String) {
    match recipient {
        NotificationRecipient::Session { reference, .. } if filters.any_session_of_reference => {
            let escaped: String = reference
                .chars()
                .flat_map(|c| match c {
                    '\\' | '%' | '_' => vec!['\\', c],
                    other => vec![other],
                })
                .collect();
            ("LIKE {} ESCAPE '\\'", format!("%/{escaped}"))
        }
        _ => ("= {}", recipient.id_str()),
    }
}

/// Default upper bound on `list_notifications` row count when the
/// caller didn't supply an explicit limit.
pub const DEFAULT_LIST_LIMIT: u32 = 200;

/// Immutable genesis notification schema.
///
/// We apply the schema directly rather than using sqlx's `migrate!`
/// macro because the rest-server's main `ah-local-db` crate already
/// owns the migration tracking table on the same sqlite file; a second
/// migrator using the same table would observe its rows and complain
/// "migration X was previously applied but is missing in the resolved
/// migrations".  Until both crates share a single migrator, we keep
/// our schema through a small state-aware runner that applies this file to
/// an empty database and exactly validates the catalog of every database.
///
/// The file is immutable (see `docs/Database-Migrations.md`); later schema
/// changes are appended as further numbered files and applied by this runner
/// after it.
pub const MIGRATION_SQL: &str = include_str!("../migrations/0001_notifications.sql");

/// The forward migration appended after the genesis schema: the
/// `notifications.trust` column and the `agent_session_events` queue (see
/// `specs/Agent-Notification-Channel.md` M1).
///
/// The genesis file is immutable, so this lands as its own numbered file
/// and the runner below applies it both to a fresh database (straight
/// after genesis) and to a database that still carries genesis alone.
pub const MIGRATION_0002_SQL: &str =
    include_str!("../migrations/0002_agent_notification_channel.sql");

/// The second forward migration: the `agent_session_events.supersedes` column
/// (a retraction is itself an event carrying the superseded event's id) and a
/// rebuild of the table keyed by `(org_id, session_id, id)` so a session id is
/// only ever interpreted within its own organization (see
/// `specs/Agent-Notification-Channel.md` § "The sink" and § Security).
///
/// Applied by the runner below after 0002, on both routes to the current
/// schema.
pub const MIGRATION_0003_SQL: &str =
    include_str!("../migrations/0003_agent_session_events_retraction_events.sql");

/// The third forward migration: `agent_session_reader_cursors`, the persisted
/// per-reader position a hook-mediated reader drains the queue from (see
/// `specs/Agent-Notification-Channel.md` § "The primitive: a session-scoped
/// queue", milestone M4). A hook runs as a fresh process on every tool call,
/// so the position it has delivered up to must outlive the process.
///
/// Applied by the runner below after 0003, on every route to the current
/// schema.
pub const MIGRATION_0004_SQL: &str =
    include_str!("../migrations/0004_agent_session_reader_cursors.sql");

/// The fourth forward migration: the Notification Routing A.10 tables —
/// `push_subscriptions` (the Web Push sink's subscription store),
/// `notification_escalations` (the persisted reach-order walk and failover
/// position) and `notification_preferences` (a user's reach order); see
/// `specs/Notification-Routing.md` § Database Schema.
///
/// Applied by the runner below after 0004, on every route to the current
/// schema.
pub const MIGRATION_0005_SQL: &str = include_str!("../migrations/0005_reach_order_and_push.sql");

/// The source tokens a process outside every session publishes with
/// (`specs/Notification-Routing.md` § Publish from outside the substrate).
pub const MIGRATION_0006_SQL: &str =
    include_str!("../migrations/0006_notification_source_tokens.sql");

/// Every migration file this crate embeds, as `(path relative to the crate,
/// SQL)`, in the order the runner applies them. A file added to
/// `migrations/` belongs here and in the runner; `tests/embedded_set.rs`
/// fails until it is, because the set digest of this list must equal
/// [`NOTIFICATION_EMBEDDED_SET`], the digest `build.rs` computes from the tree
/// (specs/Database-Promotion-Gates.md § Rules, rule 4).
pub const MIGRATION_FILES: [(&str, &str); 6] = [
    ("migrations/0001_notifications.sql", MIGRATION_SQL),
    (
        "migrations/0002_agent_notification_channel.sql",
        MIGRATION_0002_SQL,
    ),
    (
        "migrations/0003_agent_session_events_retraction_events.sql",
        MIGRATION_0003_SQL,
    ),
    (
        "migrations/0004_agent_session_reader_cursors.sql",
        MIGRATION_0004_SQL,
    ),
    (
        "migrations/0005_reach_order_and_push.sql",
        MIGRATION_0005_SQL,
    ),
    (
        "migrations/0006_notification_source_tokens.sql",
        MIGRATION_0006_SQL,
    ),
];

mod escalation;
mod push;
mod source_tokens;
pub use escalation::EscalationRow;
pub use push::{NewPushSubscription, PushRegistration, PushSubscription};
pub use source_tokens::{NewSourceToken, SOURCE_TOKEN_PREFIX, SourceToken, SourceTokenCreation};

// `NOTIFICATION_EMBEDDED_SET`: the root, head version, file count and set
// digest of `migrations/`, computed by `build.rs` from the files on disk.
include!(concat!(env!("OUT_DIR"), "/embedded_migration_sets.rs"));

const MIGRATION_STATE_SQL: &str = r#"
    SELECT
        EXISTS(
            SELECT 1 FROM pragma_table_info('notifications')
            WHERE name = 'tenant_id'
        ),
        EXISTS(
            SELECT 1 FROM pragma_table_info('notifications')
            WHERE name = 'org_id'
        ),
        EXISTS(
            SELECT 1 FROM pragma_table_info('notification_routes')
            WHERE name = 'tenant_id'
        ),
        EXISTS(
            SELECT 1 FROM pragma_table_info('notification_routes')
            WHERE name = 'org_id'
        ),
        EXISTS(
            SELECT 1 FROM pragma_table_info('notifications')
            WHERE name = 'trust'
        ),
        EXISTS(
            SELECT 1 FROM pragma_table_info('agent_session_events')
            WHERE name = 'supersedes'
        ),
        EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = 'agent_session_reader_cursors'
        ),
        EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = 'push_subscriptions'
        ),
        EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = 'notification_source_tokens'
        )
"#;

/// The values [`MIGRATION_STATE_SQL`] reads for a database at the current
/// schema, in its column order.
/// One flag per probe of [`MIGRATION_STATE_SQL`], in its order.
type SchemaState = (i64, i64, i64, i64, i64, i64, i64, i64, i64);

const CURRENT_SCHEMA_STATE: SchemaState = (0, 1, 0, 1, 1, 1, 1, 1, 1);

/// Whether the migration lock table exists — probed before the migration
/// transaction opens. See [`NotificationStore::run_migrations`].
const MIGRATION_LOCK_TABLE_EXISTS_SQL: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_master \
     WHERE type = 'table' AND name = 'ah_notification_migration_lock')";

/// The table the migration lock row lives in. Run inside the migration
/// transaction only when the table is absent, where it is a write.
const MIGRATION_LOCK_TABLE_SQL: &str = r#"
    CREATE TABLE IF NOT EXISTS ah_notification_migration_lock (
        id INTEGER PRIMARY KEY CHECK (id = 1)
    )
"#;

/// The migration transaction's first statement: a write, so the transaction
/// takes SQLite's writer lock before it has read anything.
const MIGRATION_LOCK_SQL: &str = r#"
    INSERT INTO ah_notification_migration_lock (id)
    VALUES (1)
    ON CONFLICT(id) DO UPDATE SET id = excluded.id
"#;

const NOTIFICATION_COLUMNS: &[&str] = &[
    "id",
    "org_id",
    "recipient_kind",
    "recipient_id",
    "kind",
    "urgency",
    "source_kind",
    "source_ref",
    "payload",
    "expect_response",
    "response_schema",
    "state",
    "correlation_id",
    "idempotency_key",
    "created_at",
    "expires_at",
    "completed_at",
    // Appended by 0002 — `ALTER TABLE ADD COLUMN` puts it last, and the
    // fresh-database path applies 0001 then 0002, so both routes to the
    // current schema agree on this order.
    "trust",
];
const AGENT_SESSION_EVENT_COLUMNS: &[&str] = &[
    "org_id",
    "session_id",
    "id",
    "ts",
    "kind",
    "severity",
    "source",
    "summary",
    "follow_up",
    "trust",
    "correlation_id",
    "retracted",
    // Appended by 0003, which rebuilds the table: the id this event retracts.
    "supersedes",
];
/// Added by 0004: one persisted drain position per (organization, session,
/// reader).
const AGENT_SESSION_READER_CURSOR_COLUMNS: &[&str] =
    &["org_id", "session_id", "reader", "last_id", "updated_at"];
/// Added by 0005 (A.10): the Web Push subscriptions of a user's devices.
const PUSH_SUBSCRIPTION_COLUMNS: &[&str] = &[
    "id",
    "org_id",
    "user_id",
    "device_id",
    "device_label",
    "platform",
    "provider",
    "endpoint",
    "p256dh",
    "auth_secret",
    "created_at",
    "last_success_at",
    "last_failure",
];
/// Added by 0005 (A.10): where a notification's reach-order walk stands.
const ESCALATION_COLUMNS: &[&str] = &[
    "notification_id",
    "org_id",
    "route_id",
    "target_index",
    "deadline",
    "escalations",
];
/// Added by 0005 (A.10): a user's reach order.
const PREFERENCE_COLUMNS: &[&str] = &["org_id", "user_id", "reach_order", "updated_at"];
/// Added by 0006: the source tokens of publishers outside the substrate.
const SOURCE_TOKEN_COLUMNS: &[&str] = &[
    "id",
    "org_id",
    "name",
    "token_hash",
    "kinds",
    "recipients",
    "created_at",
];
const DELIVERY_COLUMNS: &[&str] = &[
    "id",
    "notification_id",
    "sink_id",
    "state",
    "attempts",
    "last_attempt_at",
    "last_error",
    "external_ref",
    "delivered_at",
    "responded_at",
    "response_payload",
];
const ROUTE_COLUMNS: &[&str] = &[
    "id",
    "org_id",
    "owner_scope",
    "owner_id",
    "name",
    "match_filter",
    "sink_kind",
    "sink_config",
    "priority",
    "fanout",
    "failover",
    "enabled",
    "created_at",
    "updated_at",
];
const REQUIRED_INDEXES: &[(&str, &str, &[&str], bool, bool)] = &[
    (
        "notifications_recipient",
        "notifications",
        &["org_id", "recipient_kind", "recipient_id", "state"],
        false,
        false,
    ),
    (
        "notifications_source",
        "notifications",
        &["source_kind", "source_ref"],
        false,
        false,
    ),
    (
        "notifications_idempotency",
        "notifications",
        &["org_id", "idempotency_key"],
        true,
        true,
    ),
    (
        "notification_deliveries_notif",
        "notification_deliveries",
        &["notification_id"],
        false,
        false,
    ),
    (
        "notification_deliveries_state",
        "notification_deliveries",
        &["state"],
        false,
        false,
    ),
    (
        "notification_routes_owner",
        "notification_routes",
        &["owner_scope", "owner_id", "enabled"],
        false,
        false,
    ),
    (
        "notification_routes_tenant",
        "notification_routes",
        &["org_id", "owner_scope", "enabled"],
        false,
        false,
    ),
    (
        "agent_session_events_reader",
        "agent_session_events",
        &["org_id", "session_id", "id"],
        false,
        false,
    ),
    (
        "agent_session_events_correlation",
        "agent_session_events",
        &["org_id", "session_id", "kind", "correlation_id"],
        true,
        true,
    ),
    (
        "push_subscriptions_endpoint",
        "push_subscriptions",
        &["org_id", "endpoint"],
        true,
        false,
    ),
    (
        "push_subscriptions_user",
        "push_subscriptions",
        &["org_id", "user_id"],
        false,
        false,
    ),
    (
        "notification_escalations_deadline",
        "notification_escalations",
        &["deadline"],
        false,
        false,
    ),
    (
        "notification_source_tokens_name",
        "notification_source_tokens",
        &["org_id", "name"],
        true,
        false,
    ),
    (
        "notification_source_tokens_hash",
        "notification_source_tokens",
        &["org_id", "token_hash"],
        true,
        false,
    ),
];

fn migration_schema_error(message: impl Into<String>) -> StoreError {
    StoreError::Db(sqlx::Error::Protocol(message.into()))
}

async fn validate_table_columns(
    transaction: &mut Transaction<'_, Sqlite>,
    table: &str,
    expected: &[&str],
    expected_primary_key: &[&str],
) -> Result<(), StoreError> {
    let rows = sqlx::query(&format!("PRAGMA table_info(\"{table}\")"))
        .fetch_all(&mut **transaction)
        .await?;
    let actual: Vec<String> = rows.iter().map(|row| row.get("name")).collect();
    if actual != expected {
        return Err(migration_schema_error(format!(
            "notification migration found unexpected {table} columns: \
             expected {expected:?}, found {actual:?}"
        )));
    }

    // `pk` is the 1-based position of the column inside the primary key, or
    // 0 for a column outside it — so this validates a composite key
    // (`agent_session_events`) as exactly as a single-column one.
    let mut primary_key: Vec<(i64, String)> = rows
        .iter()
        .map(|row| (row.get::<i64, _>("pk"), row.get::<String, _>("name")))
        .filter(|(position, _)| *position > 0)
        .collect();
    primary_key.sort_by_key(|(position, _)| *position);
    let primary_key: Vec<String> = primary_key.into_iter().map(|(_, name)| name).collect();
    if primary_key != expected_primary_key {
        return Err(migration_schema_error(format!(
            "notification migration requires {table} to be keyed by \
             {expected_primary_key:?}, found {primary_key:?}"
        )));
    }
    if let Some(org_id) = rows.iter().find(|row| row.get::<String, _>("name") == "org_id") {
        if org_id.get::<i64, _>("notnull") != 1 {
            return Err(migration_schema_error(format!(
                "notification migration requires {table}.org_id to be NOT NULL"
            )));
        }
    }
    Ok(())
}

/// Put the store's database into WAL mode, assigning `journal_mode` only when
/// the file is not already in it.
///
/// WAL is persistent in the database header, so a file already in WAL needs
/// nothing, and reading its mode takes no lock. A `:memory:` database reports
/// `memory` and cannot change; that result is accepted, as it was when the
/// assignment ran on every connection.
async fn ensure_wal(pool: &SqlitePool) -> Result<(), StoreError> {
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(pool).await?;
    if mode.eq_ignore_ascii_case("wal") {
        return Ok(());
    }
    let applied: String = sqlx::query_scalar("PRAGMA journal_mode = WAL").fetch_one(pool).await?;
    // A file that stays out of WAL loses the guarantee that a reader takes no
    // write lock, so refuse it rather than run in rollback mode quietly.
    if !applied.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
        return Err(StoreError::Db(sqlx::Error::Protocol(format!(
            "SQLite refused the WAL journal-mode transition: previous mode {mode:?}, \
             resulting mode {applied:?}"
        ))));
    }
    Ok(())
}

async fn validate_notification_schema(
    transaction: &mut Transaction<'_, Sqlite>,
) -> Result<(), StoreError> {
    validate_table_columns(transaction, "notifications", NOTIFICATION_COLUMNS, &["id"]).await?;
    validate_table_columns(
        transaction,
        "notification_deliveries",
        DELIVERY_COLUMNS,
        &["id"],
    )
    .await?;
    validate_table_columns(transaction, "notification_routes", ROUTE_COLUMNS, &["id"]).await?;
    validate_table_columns(
        transaction,
        "agent_session_events",
        AGENT_SESSION_EVENT_COLUMNS,
        // Composite: the id is monotonic *per session of one organization*,
        // so both are part of the key rather than mere index columns.  The
        // organization is in the key (0003) because a shared id space made a
        // session id from one organization usable against another's queue.
        &["org_id", "session_id", "id"],
    )
    .await?;
    validate_table_columns(
        transaction,
        "agent_session_reader_cursors",
        AGENT_SESSION_READER_CURSOR_COLUMNS,
        // A cursor belongs to one reader of one session of one organization;
        // the organization is in the key for the same reason it is on the
        // queue (0003).
        &["org_id", "session_id", "reader"],
    )
    .await?;
    validate_table_columns(
        transaction,
        "push_subscriptions",
        PUSH_SUBSCRIPTION_COLUMNS,
        &["id"],
    )
    .await?;
    validate_table_columns(
        transaction,
        "notification_escalations",
        ESCALATION_COLUMNS,
        &["notification_id"],
    )
    .await?;
    validate_table_columns(
        transaction,
        "notification_preferences",
        PREFERENCE_COLUMNS,
        &["org_id", "user_id"],
    )
    .await?;
    validate_table_columns(
        transaction,
        "notification_source_tokens",
        SOURCE_TOKEN_COLUMNS,
        &["id"],
    )
    .await?;

    for &(index, table, expected_columns, expected_unique, expected_partial) in REQUIRED_INDEXES {
        let metadata: Option<(String, String)> = sqlx::query_as(
            "SELECT tbl_name, sql FROM sqlite_master WHERE type = 'index' AND name = ?",
        )
        .bind(index)
        .fetch_optional(&mut **transaction)
        .await?;
        let Some((actual_table, definition)) = metadata else {
            return Err(migration_schema_error(format!(
                "notification migration is missing required index {index}"
            )));
        };
        if actual_table != table {
            return Err(migration_schema_error(format!(
                "notification migration index {index} belongs to {actual_table}, expected {table}"
            )));
        }

        let index_rows = sqlx::query(&format!("PRAGMA index_info(\"{index}\")"))
            .fetch_all(&mut **transaction)
            .await?;
        let actual_columns: Vec<String> = index_rows.iter().map(|row| row.get("name")).collect();
        if actual_columns != expected_columns {
            return Err(migration_schema_error(format!(
                "notification migration index {index} has columns {actual_columns:?}, \
                 expected {expected_columns:?}"
            )));
        }

        let index_flags: (i64, i64) = sqlx::query_as(&format!(
            "SELECT \"unique\", partial FROM pragma_index_list(\"{table}\") WHERE name = ?"
        ))
        .bind(index)
        .fetch_one(&mut **transaction)
        .await?;
        if (index_flags.0 != 0, index_flags.1 != 0) != (expected_unique, expected_partial) {
            return Err(migration_schema_error(format!(
                "notification migration index {index} has unique/partial flags {:?}, expected {:?}",
                (index_flags.0 != 0, index_flags.1 != 0),
                (expected_unique, expected_partial)
            )));
        }
        if definition.contains("tenant_id") {
            return Err(migration_schema_error(format!(
                "notification migration index {index} still references tenant_id"
            )));
        }
    }

    let delivery_foreign_keys: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT \"table\", \"from\", \"to\", on_delete \
         FROM pragma_foreign_key_list('notification_deliveries') ORDER BY id, seq",
    )
    .fetch_all(&mut **transaction)
    .await?;
    let expected_foreign_keys = vec![(
        "notifications".to_string(),
        "notification_id".to_string(),
        "id".to_string(),
        "NO ACTION".to_string(),
    )];
    if delivery_foreign_keys != expected_foreign_keys {
        return Err(migration_schema_error(format!(
            "notification migration found unexpected delivery foreign keys: \
             expected {expected_foreign_keys:?}, found {delivery_foreign_keys:?}"
        )));
    }

    Ok(())
}

/// A process-wide adjustment of the connect options
/// [`NotificationStore::open_at_url`] opens a file with: given the file and
/// the options, the options to use.
pub type SqliteConnectHook = fn(&std::path::Path, SqliteConnectOptions) -> SqliteConnectOptions;

static SQLITE_CONNECT_HOOK: std::sync::OnceLock<SqliteConnectHook> = std::sync::OnceLock::new();

/// Install this process's [`SqliteConnectHook`], once; a second install is
/// ignored. `ah` (and the standalone `llm-api-proxy`) installs one at start
/// that keys the daemon's encrypted `daemon.sqlite` with the daemon key the
/// process holds or loads (SDS3, `ah_local_db::daemon_db_key`), so this crate
/// needs no knowledge of keys.
pub fn install_sqlite_connect_hook(hook: SqliteConnectHook) {
    let _ = SQLITE_CONNECT_HOOK.set(hook);
}

/// `options` for the SQLite file `file`, adjusted by the process's
/// [`SqliteConnectHook`] when one is installed: every pool this crate opens
/// on a file goes through it.
pub(crate) fn apply_sqlite_connect_hook(
    file: &std::path::Path,
    options: SqliteConnectOptions,
) -> SqliteConnectOptions {
    match SQLITE_CONNECT_HOOK.get() {
        Some(hook) => hook(file, options),
        None => options,
    }
}

/// A process-wide adjustment of the options of each SQLite pool this crate
/// opens on a file: given the pool's name (`notification` for the store's
/// pool, `notification_poll` for its background polls) and its options, the
/// options to use. The hub installs one that reads each connection's page
/// cache when it is released (`ah_local_db::db_status::observe_named_sqlite_pool`;
/// `specs/State-Persistence.md` § Concurrency and Locking), so this crate
/// needs no knowledge of it.
pub type SqlitePoolObserver = fn(&'static str, SqlitePoolOptions) -> SqlitePoolOptions;

static SQLITE_POOL_OBSERVER: std::sync::OnceLock<SqlitePoolObserver> = std::sync::OnceLock::new();

/// Install this process's [`SqlitePoolObserver`], once; a second install is
/// ignored. Pools opened before it are not observed.
pub fn install_sqlite_pool_observer(observer: SqlitePoolObserver) {
    let _ = SQLITE_POOL_OBSERVER.set(observer);
}

/// `options` of the pool `name`, adjusted by the process's
/// [`SqlitePoolObserver`] when one is installed.
fn observe_sqlite_pool(name: &'static str, options: SqlitePoolOptions) -> SqlitePoolOptions {
    match SQLITE_POOL_OBSERVER.get() {
        Some(observer) => observer(name, options),
        None => options,
    }
}

/// sqlx-backed CRUD store for notification routes (and stubs for
/// notifications + deliveries; those operations land in A.2).
///
/// Cheap to clone (holds a `SqlitePool`).
#[derive(Clone)]
pub struct NotificationStore {
    pool: SqlitePool,
    /// Where the routing configuration (`notification_routes`) lives (see
    /// [`RouteBackend`]).
    routes: RouteBackend,
    /// Where the inbox tables (`notifications`, `notification_deliveries`) live
    /// (see [`InboxBackend`]). The agent-notification queue always lives in
    /// `pool`: it is per-machine state.
    inbox: InboxBackend,
    /// The quiet connection the background polls read through, opened on
    /// first use (see [`PollPool`]). Shared by clones, so one store's polls
    /// hold one connection.
    polls: Arc<OnceLock<PollPool>>,
}

/// The connection pool of the store's background polls: one connection to
/// the database holding the inbox tables, with statement logging disabled.
///
/// The escalation sweep (`Escalator::spawn`) asks for due escalations
/// twice a second for the daemon's lifetime. On the store's own pools,
/// which keep sqlx's default statement logging, every poll was a logged
/// statement: an idle hub logged several a second at DEBUG, and a test
/// waiting for a quiet statement log never saw one. The poll's statements
/// carry no information an operator acts on; what the sweep then does with a
/// due row runs on the store's pools and is logged as before.
/// <https://docs.rs/sqlx/0.8/sqlx/trait.ConnectOptions.html#method.disable_statement_logging>
#[derive(Clone)]
enum PollPool {
    Sqlite(SqlitePool),
    Postgres(sqlx::PgPool),
}

/// The connect options of `pool` with statement logging disabled: the same
/// file, key and pragmas, for a connection whose statements are not logged.
pub(crate) fn quiet_sqlite_options(pool: &SqlitePool) -> SqliteConnectOptions {
    (*pool.connect_options()).clone().disable_statement_logging()
}

/// Where a [`NotificationStore`] keeps its routes.
#[derive(Clone)]
enum RouteBackend {
    /// The same SQLite file as everything else (the default).
    Sqlite,
    /// The hub's PostgreSQL, in the single-owner PostgreSQL deployment mode
    /// (`specs/One-Click-Cloud-Launchers.md` § Database Profile Selection). The
    /// SQLite `notification_routes` table is then never read or written.
    Postgres(sqlx::PgPool),
}

/// Where a [`NotificationStore`] keeps its inbox tables.
#[derive(Clone)]
enum InboxBackend {
    /// The same SQLite file as everything else (the default).
    Sqlite,
    /// The hub's PostgreSQL, in the single-owner PostgreSQL deployment mode:
    /// the inbox is hub state. The SQLite `notifications` and
    /// `notification_deliveries` tables are then never read or written.
    Postgres(sqlx::PgPool),
}

/// A `BEGIN IMMEDIATE` transaction on one pooled connection (production
/// hotfix HF11, 0.6.18), the shape of `ah_local_db`'s `ImmediateTx`.
///
/// sqlx 0.8.0's `Pool::begin` issues a deferred `BEGIN` and has no
/// `begin_with`, so the immediate transaction is opened by hand. A pooled
/// connection must never go back to the pool with it open: for up to the
/// connection's lifetime it would hold the write lock and pin the WAL. So
/// the connection is in the guard before `BEGIN IMMEDIATE` is sent; a failed
/// `COMMIT` is rolled back; and a guard dropped before its end (its future
/// cancelled, or a panic) detaches (closes) the connection, which rolls the
/// transaction back, instead of returning it to the pool. A connection is
/// returned only after a `BEGIN` that failed (nothing open), a `COMMIT` or a
/// `ROLLBACK` that succeeded.
struct ImmediateTx {
    conn: Option<sqlx::pool::PoolConnection<Sqlite>>,
}

impl ImmediateTx {
    async fn begin(pool: &SqlitePool) -> Result<Self, StoreError> {
        let mut tx = Self {
            conn: Some(pool.acquire().await?),
        };
        if let Err(error) = sqlx::query("BEGIN IMMEDIATE").execute(tx.conn()).await {
            // No transaction was opened: the connection goes back as it is.
            drop(tx.conn.take());
            return Err(error.into());
        }
        Ok(tx)
    }

    fn conn(&mut self) -> &mut sqlx::SqliteConnection {
        self.conn.as_mut().expect("the transaction is open until commit or rollback")
    }

    async fn commit(mut self) -> Result<(), StoreError> {
        match sqlx::query("COMMIT").execute(self.conn()).await {
            Ok(_) => {
                drop(self.conn.take());
                Ok(())
            }
            Err(error) => {
                self.rollback().await;
                Err(error.into())
            }
        }
    }

    /// Roll back; when even that fails, the dropped guard detaches the
    /// connection.
    async fn rollback(mut self) {
        if sqlx::query("ROLLBACK").execute(self.conn()).await.is_ok() {
            drop(self.conn.take());
        }
    }
}

impl Drop for ImmediateTx {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            drop(conn.detach());
        }
    }
}

impl NotificationStore {
    /// Wrap an existing [`SqlitePool`].  The caller is responsible for
    /// running migrations (call [`Self::run_migrations`] after `new`).
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            routes: RouteBackend::Sqlite,
            inbox: InboxBackend::Sqlite,
            polls: Arc::new(OnceLock::new()),
        }
    }

    /// Keep this store's hub state, the routes and the inbox tables, in the
    /// PostgreSQL database `postgres_url` names instead of the SQLite file: the
    /// single-owner PostgreSQL mode's notification store. Connects, creates or
    /// validates the schema ([`crate::postgres_routes::migrate`]) and fails,
    /// rather than falling back to SQLite, when it cannot.
    ///
    /// Only the agent-notification queue stays in the SQLite pool this store
    /// was built over, as per-machine state. Nothing flows from the queue into
    /// the inbox: the router writes the inbox itself when it publishes.
    pub async fn with_postgres_hub_at_url(
        mut self,
        postgres_url: &str,
    ) -> Result<Self, StoreError> {
        // Three connections, the bound the hub puts on each of its stores' pools
        // so they together stay inside a server's default `max_connections`.
        // The background polls add one more, on a pool of their own
        // ([`PollPool`]), opened when the first poll runs.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .acquire_timeout(Duration::from_secs(10))
            .connect(postgres_url)
            .await?;
        crate::postgres_routes::migrate(&pool).await?;
        self.routes = RouteBackend::Postgres(pool.clone());
        self.inbox = InboxBackend::Postgres(pool);
        // The polls follow the inbox; a poll pool made before the move would
        // read the SQLite tables that are no longer used.
        self.polls = Arc::new(OnceLock::new());
        Ok(self)
    }

    /// Whether the routes are in PostgreSQL ([`Self::with_postgres_hub_at_url`]).
    pub fn routes_in_postgres(&self) -> bool {
        matches!(self.routes, RouteBackend::Postgres(_))
    }

    /// Whether the inbox tables are in PostgreSQL
    /// ([`Self::with_postgres_hub_at_url`]).
    pub fn inbox_in_postgres(&self) -> bool {
        matches!(self.inbox, InboxBackend::Postgres(_))
    }

    /// Whether the database holding the inbox answers a trivial query: the
    /// reachability probe of the WebUI inbox sink, against the store the inbox
    /// is actually in.
    pub async fn inbox_is_reachable(&self) -> bool {
        match &self.inbox {
            InboxBackend::Sqlite => {
                sqlx::query("SELECT 1").fetch_optional(&self.pool).await.is_ok()
            }
            InboxBackend::Postgres(pg) => crate::postgres_inbox::is_reachable(pg).await,
        }
    }

    /// `(id, org_id)` of the notifications still in flight whose `expires_at`
    /// is before `now`; the TTL reaper's candidate query.
    pub async fn expirable_notifications(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<(String, String)>, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::expirable_notifications(pg, now).await;
        }
        let rows = sqlx::query(
            r#"
            SELECT id, org_id
            FROM notifications
            WHERE expires_at IS NOT NULL
              AND expires_at < ?
              AND state IN ('pending', 'routing', 'delivering', 'awaiting_response')
            "#,
        )
        .bind(now.to_rfc3339())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(|row| (row.get("id"), row.get("org_id"))).collect())
    }

    /// The distinct `responsibility:<label>` references `org_id`'s
    /// `AlertsDigest` notifications created at or after `since` were addressed
    /// to, whatever their state: the responsibilities a daemon reconnecting
    /// to the hub may hold a standing entry of
    /// (Agent-Notification-Channel.md ANC-AREQ3).
    pub async fn digest_references_since(
        &self,
        org_id: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<String>, StoreError> {
        let kind = notification_kind_as_str(NotificationKind::AlertsDigest);
        let recipient_ids: Vec<String> = if let InboxBackend::Postgres(pg) = &self.inbox {
            crate::postgres_inbox::session_recipient_ids_since(pg, org_id, kind, since).await?
        } else {
            sqlx::query_scalar(
                "SELECT DISTINCT recipient_id FROM notifications \
                 WHERE org_id = ? AND recipient_kind = 'session' AND kind = ? \
                   AND created_at >= ?",
            )
            .bind(org_id)
            .bind(kind)
            .bind(since.to_rfc3339())
            .fetch_all(&self.pool)
            .await?
        };
        // `recipient_id` is `<session id>/<reference>`
        // (`NotificationRecipient::id_str`).
        let mut references: Vec<String> = recipient_ids
            .iter()
            .filter_map(|id| id.split_once('/').map(|(_, reference)| reference))
            .filter(|reference| reference.starts_with("responsibility:"))
            .map(str::to_string)
            .collect();
        references.sort();
        references.dedup();
        Ok(references)
    }

    /// Convenience constructor that opens a SqlitePool against the
    /// supplied database URL (a `sqlite:...` URL or a raw filesystem
    /// path) and runs the embedded migrations.  Used by the rest-server
    /// boot path to keep this crate's storage layout self-contained.
    ///
    /// Accepts the same shapes as
    /// [`ah_local_db::connection::Database::open`]:
    ///   * `sqlite:/path/to/file.db`
    ///   * `/path/to/file.db`
    ///   * `sqlite::memory:` (NOT recommended; see WhatsApp M2 for the
    ///     shared-cache aliasing bug).
    ///
    /// The process's [`install_sqlite_connect_hook`], when one is installed,
    /// configures the connect options of the file (SDS3: the daemon key).
    pub async fn open_at_url(url: &str) -> Result<Self, StoreError> {
        let sqlite_url = if url.starts_with("sqlite:") {
            url.to_string()
        } else {
            format!("sqlite:{url}")
        };
        // No `journal_mode` on the connect options: sqlx would issue
        // `PRAGMA journal_mode = WAL` on every pooled connection, and assigning
        // it while the file is already in WAL can ask SQLite for a transition
        // lock the busy handler cannot wait on. `ensure_wal` assigns it once.
        let options = SqliteConnectOptions::from_str(&sqlite_url)
            .map_err(|e| StoreError::Blob(format!("invalid sqlite URL: {e}")))?
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let file = options.get_filename().to_path_buf();
        let options = apply_sqlite_connect_hook(&file, options);
        let pool = observe_sqlite_pool(
            "notification",
            SqlitePoolOptions::new()
                .min_connections(1)
                .max_connections(4)
                .acquire_timeout(Duration::from_secs(10)),
        )
        .connect_with(options)
        .await?;
        ensure_wal(&pool).await?;
        let store = Self::new(pool);
        store.run_migrations().await?;
        Ok(store)
    }

    /// A store over `url` that opens **nothing** until it is used (RA-M1b,
    /// `specs/Auto-Daemonization.md` § "Work that runs once per host"): no
    /// connection, no WAL assignment, no migration. The pool connects on its
    /// first use.
    ///
    /// For a process that hands its writes to the daemon, which owns the file
    /// and its schema, and so should hold no descriptor on it while the daemon
    /// answers. The first thing that does connect (a read the queue makes
    /// itself, or a write the daemon declined) first brings the file to the
    /// state [`Self::open_at_url`] leaves it in ([`Self::prepare`]): the
    /// preparation runs once, on a connection of its own, before that
    /// connection is handed out.
    ///
    /// The process's [`install_sqlite_connect_hook`] applies, as for
    /// [`Self::open_at_url`].
    pub fn lazy_at_url(url: &str) -> Result<Self, StoreError> {
        let sqlite_url = if url.starts_with("sqlite:") {
            url.to_string()
        } else {
            format!("sqlite:{url}")
        };
        let options = SqliteConnectOptions::from_str(&sqlite_url)
            .map_err(|e| StoreError::Blob(format!("invalid sqlite URL: {e}")))?
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let file = options.get_filename().to_path_buf();
        let options = apply_sqlite_connect_hook(&file, options);
        let prepared = std::sync::Arc::new(tokio::sync::OnceCell::<()>::new());
        let prepare_options = options.clone();
        let pool_options = SqlitePoolOptions::new()
            .min_connections(0)
            .max_connections(4)
            // RA-M7b: what a wrapper reads (the retraction lookup, the wait
            // gate's log) it reads for a moment; no descriptor stays open.
            .idle_timeout(Some(Duration::from_secs(5)))
            .acquire_timeout(Duration::from_secs(10));
        let pool = observe_sqlite_pool("notification", pool_options)
            .after_connect(move |_connection, _metadata| {
                let prepared = prepared.clone();
                let options = prepare_options.clone();
                Box::pin(async move {
                    // A failed preparation is not remembered: the next
                    // connection tries again.
                    prepared
                        .get_or_try_init(|| async move {
                            let pool = SqlitePoolOptions::new()
                                .max_connections(1)
                                .acquire_timeout(Duration::from_secs(10))
                                .connect_with(options)
                                .await?;
                            let result = Self::new(pool.clone()).prepare().await;
                            pool.close().await;
                            result.map_err(|e| sqlx::Error::Protocol(e.to_string()))
                        })
                        .await
                        .map(|_| ())
                })
            })
            .connect_lazy_with(options);
        Ok(Self::new(pool))
    }

    /// Bring the file to the state [`Self::open_at_url`] leaves it in: WAL
    /// journal mode and the current schema. Idempotent, and takes no write
    /// lock on a file that is already current ([`Self::run_migrations`]).
    pub async fn prepare(&self) -> Result<(), StoreError> {
        ensure_wal(&self.pool).await?;
        self.run_migrations().await
    }

    /// The pool of the background polls ([`PollPool`]), made on first use.
    /// Lazy: it connects when the first poll runs, so a store that is never
    /// polled opens nothing more.
    fn poll_pool(&self) -> &PollPool {
        self.polls.get_or_init(|| {
            // One connection: the poll is one indexed range scan, run by one
            // task. An idle connection is closed after a minute, which a
            // sweep twice a second never reaches.
            let idle = Some(Duration::from_secs(60));
            match &self.inbox {
                InboxBackend::Sqlite => PollPool::Sqlite(
                    observe_sqlite_pool(
                        "notification_poll",
                        SqlitePoolOptions::new()
                            .min_connections(0)
                            .max_connections(1)
                            .idle_timeout(idle)
                            .acquire_timeout(Duration::from_secs(10)),
                    )
                    .connect_lazy_with(quiet_sqlite_options(&self.pool)),
                ),
                InboxBackend::Postgres(pg) => PollPool::Postgres(
                    sqlx::postgres::PgPoolOptions::new()
                        .min_connections(0)
                        .max_connections(1)
                        .idle_timeout(idle)
                        .acquire_timeout(Duration::from_secs(10))
                        .connect_lazy_with(
                            (*pg.connect_options()).clone().disable_statement_logging(),
                        ),
                ),
            }
        })
    }

    /// Borrow the underlying pool — useful for tests + the rest-server
    /// dependency wiring.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// The pool of the background polls when the inbox is on SQLite, made on
    /// first use (for tests of the pool's options and observer).
    #[doc(hidden)]
    pub fn sqlite_poll_pool(&self) -> Option<&SqlitePool> {
        match self.poll_pool() {
            PollPool::Sqlite(pool) => Some(pool),
            PollPool::Postgres(_) => None,
        }
    }

    /// Whether the database already holds the current notification schema,
    /// decided by reads alone.
    ///
    /// The probe runs in a deferred transaction whose statements are all reads.
    /// In WAL mode a reader never blocks the daemon's writer, and a reader does
    /// not need the write lock, so this returns while another connection holds
    /// it. A schema that is not current returns `false` and the caller takes the
    /// migration path. A current schema that fails the exact catalog validation
    /// is an error, as it was before this probe existed.
    async fn schema_is_current(&self) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let state: SchemaState = sqlx::query_as(MIGRATION_STATE_SQL).fetch_one(&mut *tx).await?;
        if state != CURRENT_SCHEMA_STATE {
            tx.rollback().await?;
            return Ok(false);
        }
        validate_notification_schema(&mut tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Apply the embedded genesis schema and validate the resulting catalog.
    ///
    /// A database whose notification tables still carry the pre-genesis
    /// `tenant_id` isolation column is refused rather than upgraded: such
    /// databases predate the product's first release, and the daemon's SQLite
    /// file they live in is deleted and recreated by `ah-local-db` before this
    /// runner ever sees it (see `docs/Database-Migrations.md`). Refusing keeps
    /// a standalone or hand-copied legacy file from being half-upgraded here
    /// while its other tables are not.
    pub async fn run_migrations(&self) -> Result<(), StoreError> {
        use sqlx::Executor;

        // A store already at the current schema needs no migration, and takes
        // no write lock to find that out: the daemon writes this file
        // constantly, and a launch that queued behind it would start late.
        if self.schema_is_current().await? {
            return Ok(());
        }

        // The lock table is created INSIDE the transaction only when it does
        // not exist yet. It must not otherwise be the transaction's first
        // statement: on a database where the table already exists — every
        // database after its first open, and in particular the daemon's own
        // ledger, which CLI producers open while the daemon writes to it —
        // `CREATE TABLE IF NOT EXISTS` only READS the schema, so the
        // transaction would begin with a read snapshot and have to promote it
        // for the `INSERT` below. SQLite refuses that promotion immediately
        // while another connection holds the writer lock (or has committed
        // since the snapshot), WITHOUT consulting the busy handler
        // (<https://www.sqlite.org/isolation.html>): a producer opening its
        // store under a busy daemon failed with "database is locked" well
        // inside its busy timeout, and published nothing. Where the table is
        // absent the `CREATE` is itself a write, so either way the
        // transaction's first statement takes the writer lock through the busy
        // handler. (The probe runs outside the transaction and writes nothing,
        // so a refused migration still leaves the database untouched.)
        let lock_table_exists: bool = sqlx::query_scalar(MIGRATION_LOCK_TABLE_EXISTS_SQL)
            .fetch_one(&self.pool)
            .await?;

        let mut tx = self.pool.begin().await?;
        if !lock_table_exists {
            tx.execute(MIGRATION_LOCK_TABLE_SQL).await?;
        }
        // Take the SQLite write reservation before inspecting the schema: the
        // transaction's first statement is a write, so it acquires the writer
        // lock through the busy handler, before any read snapshot exists. A
        // deferred transaction that reads first would let concurrent server
        // startups both observe the empty state, and the loser would fail
        // immediately when upgrading its read lock instead of honoring the
        // configured busy timeout. Keeping this write inside an ordinary SQLx
        // transaction also preserves cancellation-safe rollback.
        tx.execute(MIGRATION_LOCK_SQL).await?;
        let state: SchemaState = sqlx::query_as(MIGRATION_STATE_SQL).fetch_one(&mut *tx).await?;

        match state {
            // Fresh database: create the genesis schema, then every
            // migration appended after it.
            (0, 0, 0, 0, 0, 0, 0, 0, 0) => {
                tx.execute(MIGRATION_SQL).await?;
                tx.execute(MIGRATION_0002_SQL).await?;
                tx.execute(MIGRATION_0003_SQL).await?;
                tx.execute(MIGRATION_0004_SQL).await?;
                tx.execute(MIGRATION_0005_SQL).await?;
                tx.execute(MIGRATION_0006_SQL).await?;
            }
            // Genesis-only database, written by a binary that predates
            // 0002: apply the pending forward migrations.  `ALTER TABLE ADD
            // COLUMN` is not idempotent, which is why the pending set is
            // decided by the schema probe above rather than by re-running
            // the files and ignoring errors.
            (0, 1, 0, 1, 0, 0, 0, 0, 0) => {
                tx.execute(MIGRATION_0002_SQL).await?;
                tx.execute(MIGRATION_0003_SQL).await?;
                tx.execute(MIGRATION_0004_SQL).await?;
                tx.execute(MIGRATION_0005_SQL).await?;
                tx.execute(MIGRATION_0006_SQL).await?;
            }
            // Written by a binary that had 0002 but not 0003.
            (0, 1, 0, 1, 1, 0, 0, 0, 0) => {
                tx.execute(MIGRATION_0003_SQL).await?;
                tx.execute(MIGRATION_0004_SQL).await?;
                tx.execute(MIGRATION_0005_SQL).await?;
                tx.execute(MIGRATION_0006_SQL).await?;
            }
            // Written by a binary that had 0003 but not 0004 (the hook
            // reader's cursor table).
            (0, 1, 0, 1, 1, 1, 0, 0, 0) => {
                tx.execute(MIGRATION_0004_SQL).await?;
                tx.execute(MIGRATION_0005_SQL).await?;
                tx.execute(MIGRATION_0006_SQL).await?;
            }
            // Written by a binary that had 0004 but not 0005 (the A.10
            // push, escalation and preference tables).
            (0, 1, 0, 1, 1, 1, 1, 0, 0) => {
                tx.execute(MIGRATION_0005_SQL).await?;
                tx.execute(MIGRATION_0006_SQL).await?;
            }
            // Written by a binary that had 0005 but not 0006 (the source
            // tokens).
            (0, 1, 0, 1, 1, 1, 1, 1, 0) => {
                tx.execute(MIGRATION_0006_SQL).await?;
            }
            // Current database: nothing to apply; the exact validation below
            // still refuses a catalog that drifted (a dropped index, say)
            // rather than quietly recreating parts of it.
            (0, 1, 0, 1, 1, 1, 1, 1, 1) => {}
            (1, 0, 1, 0, _, _, _, _, _) => {
                return Err(StoreError::Db(sqlx::Error::Protocol(
                    "legacy notification schema: the notification tables still use the \
                     pre-genesis `tenant_id` column. This database predates the genesis \
                     schema and cannot be upgraded in place; delete it so it is recreated \
                     (the ah-local-db daemon database does this automatically)"
                        .to_string(),
                )));
            }
            other => {
                return Err(StoreError::Db(sqlx::Error::Protocol(format!(
                    "inconsistent notification isolation schema: \
                     notifications(tenant_id={}, org_id={}, trust={}), \
                     notification_routes(tenant_id={}, org_id={}), \
                     agent_session_events(supersedes={}), \
                     agent_session_reader_cursors(present={}), \
                     push_subscriptions(present={}), \
                     notification_source_tokens(present={})",
                    other.0, other.1, other.4, other.2, other.3, other.5, other.6, other.7, other.8
                ))));
            }
        }

        let migrated_state: SchemaState =
            sqlx::query_as(MIGRATION_STATE_SQL).fetch_one(&mut *tx).await?;
        if migrated_state != CURRENT_SCHEMA_STATE {
            return Err(StoreError::Db(sqlx::Error::Protocol(format!(
                "notification schema finished in unexpected state: \
                 notifications(tenant_id={}, org_id={}, trust={}), \
                 notification_routes(tenant_id={}, org_id={}), \
                 agent_session_events(supersedes={}), \
                 agent_session_reader_cursors(present={}), \
                 push_subscriptions(present={}), \
                 notification_source_tokens(present={})",
                migrated_state.0,
                migrated_state.1,
                migrated_state.4,
                migrated_state.2,
                migrated_state.3,
                migrated_state.5,
                migrated_state.6,
                migrated_state.7,
                migrated_state.8
            ))));
        }
        validate_notification_schema(&mut tx).await?;

        tx.commit().await?;
        Ok(())
    }

    // ====================================================================
    // notification_routes — full CRUD (A.1 scope)
    // ====================================================================

    /// Persist a new route.  Server-assigned columns (`id`, timestamps)
    /// are filled in here; the caller passes the request body
    /// ([`NewNotificationRoute`]) plus the tenant id from the auth
    /// context.
    pub async fn create_route(
        &self,
        org_id: &str,
        body: NewNotificationRoute,
    ) -> Result<NotificationRoute, StoreError> {
        let id = Uuid::now_v7();
        let now = Utc::now();
        let route = NotificationRoute {
            id,
            org_id: org_id.to_string(),
            owner_scope: body.owner_scope,
            owner_id: body.owner_id,
            name: body.name,
            match_filter: body.match_filter,
            sink_kind: body.sink_kind,
            sink_config: body.sink_config,
            priority: body.priority,
            fanout: body.fanout,
            failover: body.failover,
            enabled: body.enabled,
            created_at: now,
            updated_at: now,
        };

        match &self.routes {
            RouteBackend::Postgres(pg) => crate::postgres_routes::insert(pg, &route).await?,
            RouteBackend::Sqlite => {
                let blobs = encode_route_blobs(&route)?;
                sqlx::query(
                    r#"
            INSERT INTO notification_routes (
                id, org_id, owner_scope, owner_id, name,
                match_filter, sink_kind, sink_config, priority, fanout,
                failover, enabled, created_at, updated_at
            ) VALUES (
                ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?,
                ?, ?, ?, ?
            )
            "#,
                )
                .bind(route.id.to_string())
                .bind(&route.org_id)
                .bind(route.owner_scope.as_str())
                .bind(&route.owner_id)
                .bind(&route.name)
                .bind(&blobs.match_filter)
                .bind(route.sink_kind.as_db_string())
                .bind(&blobs.sink_config)
                .bind(route.priority)
                .bind(route.fanout.as_db_string())
                .bind(blobs.failover.as_deref())
                .bind(i64::from(route.enabled))
                .bind(route.created_at.to_rfc3339())
                .bind(route.updated_at.to_rfc3339())
                .execute(&self.pool)
                .await?;
            }
        }

        Ok(route)
    }

    /// Fetch a route by id within the tenant.  Returns
    /// [`StoreError::RouteNotFound`] when the row doesn't exist; returns
    /// [`StoreError::RouteTenantMismatch`] when the row exists in
    /// another tenant.  The two cases are split so the handler can map
    /// to 404 vs 403.
    pub async fn get_route(
        &self,
        org_id: &str,
        id: RouteId,
    ) -> Result<NotificationRoute, StoreError> {
        let route = match &self.routes {
            RouteBackend::Postgres(pg) => crate::postgres_routes::fetch(pg, id).await?,
            RouteBackend::Sqlite => {
                let row = sqlx::query("SELECT * FROM notification_routes WHERE id = ?")
                    .bind(id.to_string())
                    .fetch_optional(&self.pool)
                    .await?;
                row.as_ref().map(row_to_route).transpose()?
            }
        };
        let route = route.ok_or(StoreError::RouteNotFound(id))?;
        if route.org_id != org_id {
            return Err(StoreError::RouteTenantMismatch(id));
        }
        Ok(route)
    }

    /// List routes belonging to the tenant, optionally narrowed by
    /// [`ListRoutesFilter`].  Sorted by `priority` desc, then
    /// `created_at` asc for deterministic ordering.
    pub async fn list_routes(
        &self,
        org_id: &str,
        filter: &ListRoutesFilter,
    ) -> Result<Vec<NotificationRoute>, StoreError> {
        if let RouteBackend::Postgres(pg) = &self.routes {
            return crate::postgres_routes::list(pg, org_id, filter).await;
        }
        // sqlx's compile-time-typed query macros don't compose well with
        // dynamic WHERE clauses (and we don't want to take a build-time
        // DATABASE_URL dependency in this workspace).  Build the SQL
        // ourselves; every bound parameter is `?`, so injection risk
        // is nil.
        let mut sql = String::from("SELECT * FROM notification_routes WHERE org_id = ?");
        if filter.owner_scope.is_some() {
            sql.push_str(" AND owner_scope = ?");
        }
        if filter.owner_id.is_some() {
            sql.push_str(" AND owner_id = ?");
        }
        if filter.enabled.is_some() {
            sql.push_str(" AND enabled = ?");
        }
        sql.push_str(" ORDER BY priority DESC, created_at ASC");

        let mut q = sqlx::query(&sql).bind(org_id);
        if let Some(scope) = filter.owner_scope {
            q = q.bind(scope.as_str());
        }
        if let Some(ref oid) = filter.owner_id {
            q = q.bind(oid.clone());
        }
        if let Some(en) = filter.enabled {
            q = q.bind(i64::from(en));
        }
        let rows = q.fetch_all(&self.pool).await?;
        rows.iter().map(row_to_route).collect()
    }

    /// Apply a partial update to a route.  Returns the updated row.
    pub async fn update_route(
        &self,
        org_id: &str,
        id: RouteId,
        patch: NotificationRoutePatch,
    ) -> Result<NotificationRoute, StoreError> {
        // Load the existing row first (also enforces the tenant check).
        let mut existing = self.get_route(org_id, id).await?;

        if let Some(name_opt) = patch.name {
            existing.name = name_opt;
        }
        if let Some(mf) = patch.match_filter {
            existing.match_filter = mf;
        }
        if let Some(sk) = patch.sink_kind {
            existing.sink_kind = sk;
        }
        if let Some(sc) = patch.sink_config {
            existing.sink_config = sc;
        }
        if let Some(p) = patch.priority {
            existing.priority = p;
        }
        if let Some(f) = patch.fanout {
            existing.fanout = f;
        }
        if let Some(fc_opt) = patch.failover {
            existing.failover = fc_opt;
        }
        if let Some(en) = patch.enabled {
            existing.enabled = en;
        }
        existing.updated_at = Utc::now();

        match &self.routes {
            RouteBackend::Postgres(pg) => {
                crate::postgres_routes::update(pg, org_id, &existing).await?
            }
            RouteBackend::Sqlite => {
                let blobs = encode_route_blobs(&existing)?;
                sqlx::query(
                    r#"
            UPDATE notification_routes
            SET name = ?,
                match_filter = ?,
                sink_kind = ?,
                sink_config = ?,
                priority = ?,
                fanout = ?,
                failover = ?,
                enabled = ?,
                updated_at = ?
            WHERE id = ? AND org_id = ?
            "#,
                )
                .bind(&existing.name)
                .bind(&blobs.match_filter)
                .bind(existing.sink_kind.as_db_string())
                .bind(&blobs.sink_config)
                .bind(existing.priority)
                .bind(existing.fanout.as_db_string())
                .bind(blobs.failover.as_deref())
                .bind(i64::from(existing.enabled))
                .bind(existing.updated_at.to_rfc3339())
                .bind(existing.id.to_string())
                .bind(org_id)
                .execute(&self.pool)
                .await?;
            }
        }

        Ok(existing)
    }

    /// Delete a route by id within the tenant.  Returns
    /// [`StoreError::RouteNotFound`] or [`StoreError::RouteTenantMismatch`]
    /// when appropriate, matching [`Self::get_route`]'s semantics.
    pub async fn delete_route(&self, org_id: &str, id: RouteId) -> Result<(), StoreError> {
        // Pre-check so we can distinguish 404 from 403.
        let _ = self.get_route(org_id, id).await?;
        match &self.routes {
            RouteBackend::Postgres(pg) => crate::postgres_routes::delete(pg, org_id, id).await?,
            RouteBackend::Sqlite => {
                sqlx::query("DELETE FROM notification_routes WHERE id = ? AND org_id = ?")
                    .bind(id.to_string())
                    .bind(org_id)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    // ====================================================================
    // notifications + deliveries — full implementations (A.2 scope)
    //
    // The state machine for the synchronous happy path lives in
    // [`crate::state_machine`].  This layer is just the persistence
    // surface — the router decides which transitions to apply.
    // ====================================================================

    /// Persist a fresh notification.  Server-assigned fields (`id`,
    /// `state`, `created_at`) are populated here from `org_id` + the
    /// supplied [`NewNotification`].  Initial state is
    /// [`NotificationState::Pending`] — the caller (the router) then
    /// advances it through Routing / Delivering / Completed.
    pub async fn create_notification(
        &self,
        org_id: &str,
        body: &NewNotification,
    ) -> Result<Notification, StoreError> {
        let id = Uuid::now_v7();
        let now = Utc::now();
        let notif = Notification {
            id,
            org_id: org_id.to_string(),
            recipient: body.recipient.clone(),
            kind: body.kind,
            urgency: body.urgency,
            source: body.source.clone(),
            trust: body.trust,
            payload: body.payload.clone(),
            expect_response: body.expect_response,
            response_schema: body.response_schema.clone(),
            state: NotificationState::Pending,
            created_at: now,
            expires_at: body.expires_at,
            completed_at: None,
            correlation_id: body.correlation_id.clone(),
            idempotency_key: body.idempotency_key.clone(),
        };
        self.insert_notification(&notif).await?;
        Ok(notif)
    }

    async fn insert_notification(&self, notif: &Notification) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::insert_notification(pg, notif).await;
        }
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
                ?, ?, ?, ?,
                ?, ?, ?, ?,
                ?, ?, ?,
                ?, ?, ?,
                ?, ?, ?, ?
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
        .bind(i64::from(notif.expect_response))
        .bind(response_schema_blob.as_deref())
        .bind(notif.state.as_str())
        .bind(&notif.correlation_id)
        .bind(&notif.idempotency_key)
        .bind(notif.created_at.to_rfc3339())
        .bind(notif.expires_at.map(|t| t.to_rfc3339()))
        .bind(notif.completed_at.map(|t| t.to_rfc3339()))
        .bind(notif.trust.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetch a notification by id, tenant-scoped.
    pub async fn get_notification(
        &self,
        org_id: &str,
        id: NotificationId,
    ) -> Result<Option<Notification>, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::get_notification(pg, org_id, id).await;
        }
        let row = sqlx::query("SELECT * FROM notifications WHERE id = ? AND org_id = ?")
            .bind(id.to_string())
            .bind(org_id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(r) => Ok(Some(row_to_notification(&r)?)),
            None => Ok(None),
        }
    }

    /// List notifications for the (tenant, recipient) pair with optional
    /// filters.  Ordered by `created_at DESC` (newest first) so the
    /// inbox UI doesn't paginate the wrong direction.
    pub async fn list_notifications(
        &self,
        org_id: &str,
        recipient: &NotificationRecipient,
        filters: &ListNotificationsFilters,
    ) -> Result<Vec<Notification>, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::list_notifications(pg, org_id, recipient, filters).await;
        }
        let (recipient_op, recipient_id) = recipient_id_match(recipient, filters);
        let mut sql = format!(
            "SELECT * FROM notifications \
             WHERE org_id = ? AND recipient_kind = ? AND recipient_id {}",
            recipient_op.replace("{}", "?")
        );
        if filters.since.is_some() {
            sql.push_str(" AND created_at >= ?");
        }
        if filters.until.is_some() {
            sql.push_str(" AND created_at < ?");
        }
        if filters.state.is_some() {
            sql.push_str(" AND state = ?");
        }
        if filters.open_only {
            // The terminal states are literals of the enum's own strings,
            // never caller input.
            let terminal: Vec<String> = TERMINAL_NOTIFICATION_STATES
                .iter()
                .map(|state| format!("'{}'", state.as_str()))
                .collect();
            sql.push_str(" AND state NOT IN (");
            sql.push_str(&terminal.join(", "));
            sql.push(')');
        }
        // The kind matcher is applied in SQL, before the row limit: filtered
        // after it, a page of other kinds' newer rows would hide the matching
        // ones (a `limit = 50` listing of browser handoffs behind 50 newer
        // task notifications returned nothing). An empty `AnyOf` matches
        // nothing and an empty `NoneOf` everything, as in
        // `kind_matcher_matches`.
        let kind_binds: Vec<&'static str> = match &filters.kind {
            Some(
                NotificationKindMatcher::AnyOf(kinds) | NotificationKindMatcher::NoneOf(kinds),
            ) => kinds.iter().map(|kind| notification_kind_as_str(*kind)).collect(),
            None => Vec::new(),
        };
        match &filters.kind {
            Some(NotificationKindMatcher::AnyOf(kinds)) if kinds.is_empty() => {
                sql.push_str(" AND 0");
            }
            Some(NotificationKindMatcher::AnyOf(_)) => {
                sql.push_str(" AND kind IN (");
                sql.push_str(&vec!["?"; kind_binds.len()].join(", "));
                sql.push(')');
            }
            Some(NotificationKindMatcher::NoneOf(kinds)) if !kinds.is_empty() => {
                sql.push_str(" AND kind NOT IN (");
                sql.push_str(&vec!["?"; kind_binds.len()].join(", "));
                sql.push(')');
            }
            Some(NotificationKindMatcher::NoneOf(_)) | None => {}
        }
        sql.push_str(" ORDER BY created_at DESC LIMIT ?");

        let recipient_kind = recipient.kind_str().to_string();
        let mut q = sqlx::query(&sql).bind(org_id).bind(&recipient_kind).bind(&recipient_id);
        if let Some(s) = filters.since {
            q = q.bind(s.to_rfc3339());
        }
        if let Some(u) = filters.until {
            q = q.bind(u.to_rfc3339());
        }
        if let Some(st) = filters.state {
            q = q.bind(st.as_str());
        }
        for kind in &kind_binds {
            q = q.bind(*kind);
        }
        let limit = filters.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        q = q.bind(i64::from(limit));
        let rows = q.fetch_all(&self.pool).await?;
        let mut out: Vec<Notification> =
            rows.iter().map(row_to_notification).collect::<Result<_, _>>()?;
        // The SQL already selected by kind; this keeps the result exact
        // should a stored kind string ever decode to a different kind.
        if let Some(matcher) = &filters.kind {
            out.retain(|n| kind_matcher_matches(matcher, n.kind));
        }
        Ok(out)
    }

    /// Create a delivery row in [`DeliveryState::Pending`].  Returns the
    /// persisted [`Delivery`].
    pub async fn create_delivery(
        &self,
        notification_id: NotificationId,
        sink_id: &str,
    ) -> Result<Delivery, StoreError> {
        let delivery = Delivery {
            id: Uuid::now_v7(),
            notification_id,
            sink_id: sink_id.to_string(),
            state: DeliveryState::Pending,
            attempts: 0,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        };
        if let InboxBackend::Postgres(pg) = &self.inbox {
            crate::postgres_inbox::insert_delivery(pg, &delivery).await?;
            return Ok(delivery);
        }
        sqlx::query(
            r#"
            INSERT INTO notification_deliveries (
                id, notification_id, sink_id, state,
                attempts, last_attempt_at, last_error, external_ref,
                delivered_at, responded_at, response_payload
            ) VALUES (
                ?, ?, ?, ?,
                ?, ?, ?, ?,
                ?, ?, ?
            )
            "#,
        )
        .bind(delivery.id.to_string())
        .bind(delivery.notification_id.to_string())
        .bind(&delivery.sink_id)
        .bind(delivery.state.as_str())
        .bind(i64::from(delivery.attempts))
        .bind::<Option<String>>(None)
        .bind::<Option<String>>(None)
        .bind::<Option<String>>(None)
        .bind::<Option<String>>(None)
        .bind::<Option<String>>(None)
        .bind::<Option<Vec<u8>>>(None)
        .execute(&self.pool)
        .await?;
        Ok(delivery)
    }

    /// Move a delivery to `new_state`, as a compare-and-set: the move applies
    /// only when the delivery is in a state it is allowed from
    /// (`crate::state_machine::delivery_state_may_change`), checked by the
    /// `UPDATE` itself. A terminal state is never left (except
    /// `acknowledged` → `responded`), so the first writer to record one wins:
    /// the router's `delivered` after a sink answers does not overwrite an
    /// acknowledgement the recipient made while the sink was delivering.
    ///
    /// A move that applies records the new state with a fresh
    /// `last_attempt_at`; into `delivered`, `acknowledged` or `responded` it
    /// also stamps `delivered_at` when the row has none; into `acknowledged` or
    /// `responded` it sets `responded_at`; into `delivering` from another state
    /// it counts an attempt. `response` is recorded only by a move into
    /// [`DeliveryState::Responded`].
    ///
    /// Returns [`DeliveryTransition::Refused`] with the delivery's state, and
    /// writes nothing, when the move is not allowed from it;
    /// [`StoreError::DeliveryNotFound`] when there is no such delivery.
    pub async fn update_delivery_state(
        &self,
        delivery_id: DeliveryId,
        new_state: DeliveryState,
        response: Option<&ResponsePayload>,
    ) -> Result<DeliveryTransition, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::update_delivery_state(
                pg,
                delivery_id,
                new_state,
                response,
            )
            .await;
        }
        let change = DeliveryStateChange::new(new_state, response)?;
        let written = sqlx::query(&format!(
            r#"
            UPDATE notification_deliveries
            SET state = ?,
                attempts = attempts + CASE WHEN state = 'delivering' THEN 0 ELSE ? END,
                last_attempt_at = ?,
                delivered_at = COALESCE(delivered_at, ?),
                responded_at = COALESCE(?, responded_at),
                response_payload = COALESCE(?, response_payload)
            WHERE id = ? AND state IN ({allowed_from})
            "#,
            allowed_from = change.allowed_from_sql,
        ))
        .bind(new_state.as_str())
        .bind(change.attempts_bump)
        .bind(&change.now)
        .bind(&change.delivered_at)
        .bind(&change.responded_at)
        .bind(&change.response_blob)
        .bind(delivery_id.to_string())
        .execute(&self.pool)
        .await?
        .rows_affected();
        if written > 0 {
            return Ok(DeliveryTransition::Applied);
        }
        let current: Option<String> =
            sqlx::query_scalar("SELECT state FROM notification_deliveries WHERE id = ?")
                .bind(delivery_id.to_string())
                .fetch_optional(&self.pool)
                .await?;
        DeliveryStateChange::refused(delivery_id, current)
    }

    /// Record `external_ref` from a `DeliveryReceipt` so subsequent
    /// `Sink::retract` calls can locate the prior message.  Called
    /// after a successful `deliver()` but before the state transition
    /// to `Delivered` so the row is fully populated when the state
    /// change becomes observable.
    pub async fn set_delivery_external_ref(
        &self,
        delivery_id: DeliveryId,
        external_ref: Option<&str>,
    ) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::set_delivery_external_ref(pg, delivery_id, external_ref)
                .await;
        }
        sqlx::query("UPDATE notification_deliveries SET external_ref = ? WHERE id = ?")
            .bind(external_ref)
            .bind(delivery_id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Record the last error string on a delivery row (used when a sink
    /// reports `SinkError::Unavailable` / `Rejected` / `Transient`).
    pub async fn set_delivery_last_error(
        &self,
        delivery_id: DeliveryId,
        error: Option<&str>,
    ) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::set_delivery_last_error(pg, delivery_id, error).await;
        }
        sqlx::query("UPDATE notification_deliveries SET last_error = ? WHERE id = ?")
            .bind(error)
            .bind(delivery_id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Overwrite the notification's recipient (used by the
    /// `/reassign` REST endpoint).  Writes both the discriminator and
    /// the id column so subsequent inbox listings see the new
    /// recipient immediately.  Caller is responsible for not calling
    /// this on terminal notifications — the handler returns 409 in
    /// that case.
    pub async fn set_recipient(
        &self,
        org_id: &str,
        id: NotificationId,
        recipient: &NotificationRecipient,
    ) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::set_recipient(pg, org_id, id, recipient).await;
        }
        sqlx::query(
            r#"
            UPDATE notifications
            SET recipient_kind = ?,
                recipient_id = ?
            WHERE id = ? AND org_id = ?
            "#,
        )
        .bind(recipient.kind_str())
        .bind(recipient.id_str())
        .bind(id.to_string())
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Apply a state-machine transition to the parent notification.
    /// Records `completed_at` when entering a terminal state.
    pub async fn update_notification_state(
        &self,
        org_id: &str,
        id: NotificationId,
        new_state: NotificationState,
    ) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::update_notification_state(pg, org_id, id, new_state)
                .await;
        }
        let now = Utc::now();
        let completed_at = match new_state {
            NotificationState::Completed
            | NotificationState::Failed
            | NotificationState::Expired => Some(now.to_rfc3339()),
            _ => None,
        };
        sqlx::query(
            r#"
            UPDATE notifications
            SET state = ?,
                completed_at = COALESCE(completed_at, ?)
            WHERE id = ? AND org_id = ?
            "#,
        )
        .bind(new_state.as_str())
        .bind(completed_at)
        .bind(id.to_string())
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Find the single *live* (non-terminal) notification for a
    /// `(tenant, correlation_id)` pair, if any.  A level-triggered source
    /// republishes on every evaluation pass keyed by a stable
    /// `correlation_id`; this locates the item to update in place (or
    /// confirms none exists yet, so a fresh one must be created).  Returns
    /// the most recent live match (newest `created_at` first) so a
    /// pathological duplicate never re-alerts.
    pub async fn find_live_by_correlation(
        &self,
        org_id: &str,
        correlation_id: &str,
    ) -> Result<Option<Notification>, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::find_live_by_correlation(pg, org_id, correlation_id)
                .await;
        }
        let rows = sqlx::query(
            "SELECT * FROM notifications \
             WHERE org_id = ? AND correlation_id = ? \
             ORDER BY created_at DESC",
        )
        .bind(org_id)
        .bind(correlation_id)
        .fetch_all(&self.pool)
        .await?;
        for r in &rows {
            let notif = row_to_notification(r)?;
            if !notif.state.is_terminal() {
                return Ok(Some(notif));
            }
        }
        Ok(None)
    }

    /// The notification of `org_id` published under `idempotency_key`, in
    /// any state and for any recipient, if there is one. The key is unique
    /// per tenant (`notifications_idempotency`), so a source that must alert
    /// once per occurrence whoever it alerts reads this before it publishes.
    pub async fn find_by_idempotency_key(
        &self,
        org_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<Notification>, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::find_by_idempotency_key(pg, org_id, idempotency_key)
                .await;
        }
        let row = sqlx::query(
            "SELECT * FROM notifications WHERE org_id = ? AND idempotency_key = ? LIMIT 1",
        )
        .bind(org_id)
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(row_to_notification).transpose()
    }

    /// Update a live notification's `payload` in place (the level-triggered
    /// "condition-mirrored" update): the item's title/body/extras are
    /// rewritten to mirror the *current* condition without creating a new
    /// delivery or re-alerting.  The parent state and existing deliveries
    /// are left untouched.  No-op on a terminal notification.
    pub async fn update_notification_payload(
        &self,
        org_id: &str,
        id: NotificationId,
        payload: &NotificationPayload,
    ) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::update_notification_payload(pg, org_id, id, payload)
                .await;
        }
        let payload_blob =
            serde_json::to_vec(payload).map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
        sqlx::query(
            "UPDATE notifications SET payload = ? \
             WHERE id = ? AND org_id = ? \
             AND state NOT IN ('completed','failed','expired','retracted')",
        )
        .bind(&payload_blob)
        .bind(id.to_string())
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Move an open notification to [`NotificationState::Expired`]; a
    /// notification already in a terminal state is left as it is (a
    /// response that won the race keeps its `Completed`). Returns whether
    /// this call expired it.
    pub async fn expire_if_open(
        &self,
        org_id: &str,
        id: NotificationId,
    ) -> Result<bool, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::close_if_open(
                pg,
                org_id,
                id,
                NotificationState::Expired,
            )
            .await;
        }
        let done = sqlx::query(
            "UPDATE notifications \
             SET state = 'expired', completed_at = COALESCE(completed_at, ?) \
             WHERE id = ? AND org_id = ? \
             AND state NOT IN ('completed','failed','expired','retracted')",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(id.to_string())
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Move an open notification to [`NotificationState::Retracted`] (its
    /// source withdrew it: the requester was cancelled or died); a terminal
    /// notification is left as it is. Returns whether this call retracted it.
    pub async fn retract_if_open(
        &self,
        org_id: &str,
        id: NotificationId,
    ) -> Result<bool, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::close_if_open(
                pg,
                org_id,
                id,
                NotificationState::Retracted,
            )
            .await;
        }
        let done = sqlx::query(
            "UPDATE notifications \
             SET state = 'retracted', completed_at = COALESCE(completed_at, ?) \
             WHERE id = ? AND org_id = ? \
             AND state NOT IN ('completed','failed','expired','retracted')",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(id.to_string())
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Set one key of a notification's `payload.extras` to `value`, whatever
    /// the notification's state.
    ///
    /// Unlike [`Self::update_notification_payload`] (the level-triggered
    /// in-place update, which never touches a terminal row), this is an
    /// annotation the source keeps current through and after the
    /// notification's life: the browser handoff measurements of
    /// `specs/Browser-Automation/README.md` § "Handoff measurements" are
    /// written while the person works and again once the flow's outcome is
    /// known, after the response completed the notification. Title, body
    /// and every other extras key are left untouched. The read-modify-write
    /// runs in one immediate transaction so two writers of different keys
    /// never lose each other's update.
    pub async fn set_payload_extra(
        &self,
        org_id: &str,
        id: NotificationId,
        key: &str,
        value: serde_json::Value,
    ) -> Result<(), StoreError> {
        self.update_payload_extras(org_id, id, move |extras| {
            extras.insert(key.to_string(), value);
        })
        .await
    }

    /// Remove `payload.extras[key]` of notification `id` (a no-op when the
    /// key is absent), under the same transaction as
    /// [`Self::set_payload_extra`]. Used to drop a secret a notification no
    /// longer needs (a handoff's remote-view URL once the handoff ended).
    pub async fn remove_payload_extra(
        &self,
        org_id: &str,
        id: NotificationId,
        key: &str,
    ) -> Result<(), StoreError> {
        self.update_payload_extras(org_id, id, move |extras| {
            extras.remove(key);
        })
        .await
    }

    /// Read-modify-write of notification `id`'s `payload.extras` object in
    /// one immediate transaction.
    async fn update_payload_extras(
        &self,
        org_id: &str,
        id: NotificationId,
        update: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
    ) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::update_payload_extras(pg, org_id, id, update).await;
        }
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let conn = tx.conn();
        let result: Result<(), StoreError> = async {
            let row = sqlx::query("SELECT payload FROM notifications WHERE id = ? AND org_id = ?")
                .bind(id.to_string())
                .bind(org_id)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or(StoreError::NotificationNotFound(id))?;
            let blob: Vec<u8> = row.try_get("payload")?;
            let mut payload: NotificationPayload = serde_json::from_slice(&blob)
                .map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
            if !payload.extras.is_object() {
                payload.extras = serde_json::Value::Object(serde_json::Map::new());
            }
            if let Some(extras) = payload.extras.as_object_mut() {
                update(extras);
            }
            let blob = serde_json::to_vec(&payload)
                .map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
            sqlx::query("UPDATE notifications SET payload = ? WHERE id = ? AND org_id = ?")
                .bind(&blob)
                .bind(id.to_string())
                .bind(org_id)
                .execute(&mut *conn)
                .await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => tx.commit().await,
            Err(error) => {
                tx.rollback().await;
                Err(error)
            }
        }
    }

    /// Transition a notification to [`NotificationState::Retracted`],
    /// stamping `completed_at`.  Used by the source-initiated
    /// `retract_by_correlation` path; the caller is responsible for
    /// superseding the deliveries and calling `Sink::retract`.
    pub async fn mark_retracted(&self, org_id: &str, id: NotificationId) -> Result<(), StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::mark_retracted(pg, org_id, id).await;
        }
        sqlx::query(
            "UPDATE notifications \
             SET state = 'retracted', completed_at = COALESCE(completed_at, ?) \
             WHERE id = ? AND org_id = ?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(id.to_string())
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// List every [`Delivery`] row for the supplied notification.
    pub async fn list_deliveries(
        &self,
        notification_id: NotificationId,
    ) -> Result<Vec<Delivery>, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::list_deliveries(pg, notification_id).await;
        }
        let rows = sqlx::query(
            "SELECT * FROM notification_deliveries WHERE notification_id = ? \
             ORDER BY id ASC",
        )
        .bind(notification_id.to_string())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_delivery).collect()
    }

    /// Fetch a single delivery by id.  Returns
    /// [`StoreError::DeliveryNotFound`] when missing.
    pub async fn get_delivery(&self, id: DeliveryId) -> Result<Delivery, StoreError> {
        if let InboxBackend::Postgres(pg) = &self.inbox {
            return crate::postgres_inbox::get_delivery(pg, id)
                .await?
                .ok_or(StoreError::DeliveryNotFound(id));
        }
        let row = sqlx::query("SELECT * FROM notification_deliveries WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        let row = row.ok_or(StoreError::DeliveryNotFound(id))?;
        row_to_delivery(&row)
    }

    /// Move one of notification `id`'s deliveries to `to`, recording
    /// `response` on a move into [`DeliveryState::Responded`]: the delivery
    /// [`pick_delivery`] chooses for `to` and `sink_id_hint` among the
    /// deliveries as they are now. Returns the delivery moved, or `None` when there is none
    /// to choose. Shared by the acknowledgement and the two response paths
    /// (`crate::router::record_response`, `record_level_triggered_response`).
    ///
    /// The move is a compare-and-set ([`Self::update_delivery_state`]), and it
    /// is refused when the chosen delivery is in a terminal state the move is
    /// not allowed from: one another writer made terminal after the
    /// deliveries were read (the router's `failed` when its sink fails, the
    /// reaper's `expired`, a retraction's `superseded`), or one the sink hint
    /// fell back to. The deliveries are then read again and the choice is made
    /// among the others, so the acknowledgement or the response is recorded
    /// on a delivery that can take it, if one is left, rather than on none.
    pub(crate) async fn move_picked_delivery(
        &self,
        id: NotificationId,
        to: DeliveryState,
        response: Option<&ResponsePayload>,
        sink_id_hint: Option<&str>,
    ) -> Result<Option<Delivery>, StoreError> {
        let deliveries = self.list_deliveries(id).await?;
        self.move_picked_delivery_from(deliveries, id, to, response, sink_id_hint).await
    }

    /// [`Self::move_picked_delivery`], choosing first among `deliveries`, a
    /// read of the notification's deliveries that may already be out of date
    /// (the tests pass one taken before another writer moved a delivery).
    async fn move_picked_delivery_from(
        &self,
        mut deliveries: Vec<Delivery>,
        id: NotificationId,
        to: DeliveryState,
        response: Option<&ResponsePayload>,
        sink_id_hint: Option<&str>,
    ) -> Result<Option<Delivery>, StoreError> {
        // A refused delivery is in a terminal state that does not lead to
        // `to`, and terminal states are final, so it is never chosen again:
        // every round moves one delivery or rules one out.
        let mut refused: Vec<DeliveryId> = Vec::new();
        loop {
            deliveries.retain(|d| !refused.contains(&d.id));
            let Some(target) = pick_delivery(&deliveries, to, sink_id_hint) else {
                return Ok(None);
            };
            match self.update_delivery_state(target.id, to, response).await? {
                DeliveryTransition::Applied => return Ok(Some(target)),
                DeliveryTransition::Refused { current } => {
                    tracing::debug!(
                        delivery_id = %target.id,
                        notification_id = %id,
                        refused = to.as_str(),
                        kept = current.as_str(),
                        "the chosen delivery's terminal state refuses the move; choosing again",
                    );
                    refused.push(target.id);
                    deliveries = self.list_deliveries(id).await?;
                }
            }
        }
    }

    /// Acknowledge a notification on behalf of the recipient.
    ///
    /// Per the spec § "Inbox State Machine":
    ///   * The delivery matching `sink_id_hint` (or, with no hint, the first
    ///     `delivered` delivery, else the first one still in flight)
    ///     transitions to [`DeliveryState::Acknowledged`]
    ///     (`Self::move_picked_delivery`). A terminal delivery is never
    ///     moved: one that became terminal since it was read is passed over
    ///     for the next, and with no delivery left to take it (none created
    ///     yet, or every one terminal) no delivery records the
    ///     acknowledgement.
    ///   * For a notification with `expect_response = false`, the parent
    ///     transitions to [`NotificationState::Completed`].
    ///   * For `expect_response = true`, the parent stays in
    ///     [`NotificationState::AwaitingResponse`] until A.6 wires the
    ///     `/respond` endpoint (Acknowledge in that state is a no-op on
    ///     the parent).
    ///
    /// `recipient_user_id` is recorded only via the delivery's
    /// `last_attempt_at` (the spec doesn't yet have a per-actor audit
    /// column; the WebUI carries that signal out-of-band via the
    /// session).  Reserved for future use; currently unused by the
    /// store.
    pub async fn acknowledge_notification(
        &self,
        org_id: &str,
        id: NotificationId,
        _recipient_user_id: Option<&str>,
        sink_id_hint: Option<&str>,
    ) -> Result<(), StoreError> {
        // Look up the parent notification so we can choose between
        // Completed and AwaitingResponse for the post-ack state.
        let notif = self
            .get_notification(org_id, id)
            .await?
            .ok_or(StoreError::NotificationNotFound(id))?;

        self.move_picked_delivery(id, DeliveryState::Acknowledged, None, sink_id_hint)
            .await?;

        if !notif.expect_response {
            // Synchronous happy path: ack completes the notification.
            self.update_notification_state(org_id, id, NotificationState::Completed).await?;
        }
        Ok(())
    }
}

/// The delivery an acknowledgement or a response (a move to `to`) is recorded
/// on, among `deliveries` (in the store's order, oldest first): with a sink
/// hint, that sink's first delivery still open, else its first delivery in
/// any state; without one, the first `delivered` delivery, else the first one
/// still in flight, else the first terminal one the move still leads out of.
/// `None` when there is no such delivery.
///
/// The last choice is an `acknowledged` delivery for a response: `/acknowledge`
/// moves that delivery only, and a notification that expects a response keeps
/// waiting for it (`specs/Public/Notification-Routing.md` § "Notifications"),
/// so its response is recorded on the acknowledged delivery when no other is
/// left, as when the recipient acknowledged its only delivery while the sink
/// was delivering it. An acknowledgement never takes this choice: a delivery
/// already acknowledged is not acknowledged again.
///
/// A terminal delivery the hint falls back to is still chosen, and the
/// compare-and-set then refuses the move unless the state machine allows it
/// (`acknowledged` → `responded`, or the state it is already in).
fn pick_delivery(
    deliveries: &[Delivery],
    to: DeliveryState,
    sink_id_hint: Option<&str>,
) -> Option<Delivery> {
    match sink_id_hint {
        Some(hint) => deliveries
            .iter()
            .find(|d| d.sink_id == hint && !is_terminal_delivery(d.state))
            .or_else(|| deliveries.iter().find(|d| d.sink_id == hint)),
        None => deliveries
            .iter()
            .find(|d| d.state == DeliveryState::Delivered)
            .or_else(|| deliveries.iter().find(|d| !is_terminal_delivery(d.state)))
            .or_else(|| {
                deliveries.iter().find(|d| {
                    is_terminal_delivery(d.state)
                        && d.state != to
                        && delivery_state_may_change(d.state, to)
                })
            }),
    }
    .cloned()
}

// ============================================================================
// Helpers
// ============================================================================

/// Stable lower-camel-ish string used as the DB column value for
/// `notifications.kind`.  We use the same wire name as the JSON
/// representation so it's easy to hand-read in `sqlite3` shells.
pub(crate) fn notification_kind_as_str(k: NotificationKind) -> &'static str {
    match k {
        NotificationKind::TaskCompletion => "TaskCompletion",
        NotificationKind::TaskFailure => "TaskFailure",
        NotificationKind::FeedbackRequest => "FeedbackRequest",
        NotificationKind::ProgressUpdate => "ProgressUpdate",
        NotificationKind::ErrorEscalation => "ErrorEscalation",
        NotificationKind::HeartbeatReport => "HeartbeatReport",
        NotificationKind::General => "General",
        NotificationKind::AutomationTwoFactor => "AutomationTwoFactor",
        NotificationKind::AutomationCaptcha => "AutomationCaptcha",
        NotificationKind::AutomationLoginExpired => "AutomationLoginExpired",
        NotificationKind::AutomationAttention => "AutomationAttention",
        NotificationKind::DraftApproval => "DraftApproval",
        NotificationKind::PolicyViolationAlert => "PolicyViolationAlert",
        NotificationKind::DelegatedAgentStuck => "DelegatedAgentStuck",
        NotificationKind::DelegatedAgentCostBudgetExhausted => "DelegatedAgentCostBudgetExhausted",
        NotificationKind::AmpaAttention => "AmpaAttention",
        NotificationKind::AmpaAccountFlagged => "AmpaAccountFlagged",
        NotificationKind::AmpaRateLimit => "AmpaRateLimit",
        NotificationKind::BuildComplete => "BuildComplete",
        NotificationKind::PrReviewRequested => "PrReviewRequested",
        NotificationKind::PrMerged => "PrMerged",
        NotificationKind::ExecutorUnhealthy => "ExecutorUnhealthy",
        NotificationKind::QuotaExceeded => "QuotaExceeded",
        NotificationKind::ScheduledTaskFailed => "ScheduledTaskFailed",
        NotificationKind::ResourceCleanupSuggested => "ResourceCleanupSuggested",
        NotificationKind::SessionCacheExpiring => "SessionCacheExpiring",
        NotificationKind::UrgentCall => "UrgentCall",
        NotificationKind::AlertsDigest => "AlertsDigest",
    }
}

/// Reverse of [`notification_kind_as_str`].  Returns `None` for unknown
/// strings — the caller surfaces it via [`StoreError::UnknownEnum`].
fn notification_kind_from_str(s: &str) -> Option<NotificationKind> {
    Some(match s {
        "TaskCompletion" => NotificationKind::TaskCompletion,
        "TaskFailure" => NotificationKind::TaskFailure,
        "FeedbackRequest" => NotificationKind::FeedbackRequest,
        "ProgressUpdate" => NotificationKind::ProgressUpdate,
        "ErrorEscalation" => NotificationKind::ErrorEscalation,
        "HeartbeatReport" => NotificationKind::HeartbeatReport,
        "General" => NotificationKind::General,
        "AutomationTwoFactor" => NotificationKind::AutomationTwoFactor,
        "AutomationCaptcha" => NotificationKind::AutomationCaptcha,
        "AutomationLoginExpired" => NotificationKind::AutomationLoginExpired,
        "AutomationAttention" => NotificationKind::AutomationAttention,
        "DraftApproval" => NotificationKind::DraftApproval,
        "PolicyViolationAlert" => NotificationKind::PolicyViolationAlert,
        "DelegatedAgentStuck" => NotificationKind::DelegatedAgentStuck,
        "DelegatedAgentCostBudgetExhausted" => NotificationKind::DelegatedAgentCostBudgetExhausted,
        "AmpaAttention" => NotificationKind::AmpaAttention,
        "AmpaAccountFlagged" => NotificationKind::AmpaAccountFlagged,
        "AmpaRateLimit" => NotificationKind::AmpaRateLimit,
        "BuildComplete" => NotificationKind::BuildComplete,
        "PrReviewRequested" => NotificationKind::PrReviewRequested,
        "PrMerged" => NotificationKind::PrMerged,
        "ExecutorUnhealthy" => NotificationKind::ExecutorUnhealthy,
        "QuotaExceeded" => NotificationKind::QuotaExceeded,
        "ScheduledTaskFailed" => NotificationKind::ScheduledTaskFailed,
        "ResourceCleanupSuggested" => NotificationKind::ResourceCleanupSuggested,
        "SessionCacheExpiring" => NotificationKind::SessionCacheExpiring,
        "UrgentCall" => NotificationKind::UrgentCall,
        "AlertsDigest" => NotificationKind::AlertsDigest,
        _ => return None,
    })
}

pub(crate) fn urgency_as_str(u: Urgency) -> &'static str {
    match u {
        Urgency::Low => "Low",
        Urgency::Medium => "Medium",
        Urgency::High => "High",
        Urgency::Critical => "Critical",
    }
}

fn urgency_from_str(s: &str) -> Option<Urgency> {
    Some(match s {
        "Low" => Urgency::Low,
        "Medium" => Urgency::Medium,
        "High" => Urgency::High,
        "Critical" => Urgency::Critical,
        _ => return None,
    })
}

/// The states [`NotificationState::is_terminal`] holds for, which
/// [`ListNotificationsFilters::open_only`] leaves out.
pub(crate) const TERMINAL_NOTIFICATION_STATES: [NotificationState; 4] = [
    NotificationState::Completed,
    NotificationState::Failed,
    NotificationState::Expired,
    NotificationState::Retracted,
];

/// Check whether a [`NotificationKindMatcher`] accepts `kind`.  Lives in
/// the store so `list_notifications` can apply it without importing the
/// resolver crate (A.3 spawns one).
pub(crate) fn kind_matcher_matches(
    matcher: &NotificationKindMatcher,
    kind: NotificationKind,
) -> bool {
    match matcher {
        NotificationKindMatcher::AnyOf(kinds) => kinds.contains(&kind),
        NotificationKindMatcher::NoneOf(kinds) => !kinds.contains(&kind),
    }
}

/// Build a [`NotificationRecipient`] from the (kind, id) pair persisted
/// across `notifications.recipient_kind` + `recipient_id`.  Inverse of
/// [`NotificationRecipient::kind_str`] / `id_str`.
fn recipient_from_db(kind: &str, id: &str) -> Result<NotificationRecipient, StoreError> {
    match kind {
        "user" => Ok(NotificationRecipient::User(id.to_string())),
        "role" => {
            // `id_str` for Role is `{org_id}/{role}`.
            let (org_id, role) = id.split_once('/').ok_or_else(|| StoreError::UnknownEnum {
                column: "notifications.recipient_id (role format)",
                value: id.to_string(),
            })?;
            Ok(NotificationRecipient::Role {
                org_id: org_id.to_string(),
                role: role.to_string(),
            })
        }
        "service" => Ok(NotificationRecipient::Service {
            service_id: id.to_string(),
        }),
        "session" => {
            // `id_str` for Session is `{session_id}/{reference}`; a session id
            // never holds a `/`, so the first one splits them.
            let (session_id, reference) =
                id.split_once('/').ok_or_else(|| StoreError::UnknownEnum {
                    column: "notifications.recipient_id (session format)",
                    value: id.to_string(),
                })?;
            Ok(NotificationRecipient::Session {
                reference: reference.to_string(),
                session_id: (!session_id.is_empty()).then(|| session_id.to_string()),
            })
        }
        other => Err(StoreError::UnknownEnum {
            column: "notifications.recipient_kind",
            value: other.to_string(),
        }),
    }
}

fn source_from_db(kind: &str, ref_value: Option<&str>) -> Result<NotificationSource, StoreError> {
    // The DB stores `source_kind` + an optional `source_ref`.  We don't
    // round-trip every per-variant field (the spec's source struct has
    // some fields like `script` / `adapter` that aren't part of the
    // routing key); the loss is acceptable for A.2's scope — the
    // `Notification` returned from `list_notifications` carries the
    // discriminator + `source_ref` faithfully, which is what the
    // inbox UI needs.  Future milestones can persist the full variant
    // by stashing it in the `payload.extras` blob if needed.
    let r = ref_value.unwrap_or("").to_string();
    Ok(match kind {
        "manager_agent" => NotificationSource::ManagerAgent { session_id: r },
        "automation" => NotificationSource::Automation {
            session_id: r,
            script: String::new(),
        },
        "delegated_agent" => NotificationSource::DelegatedAgent {
            delegated_agent_id: r,
            session_id: None,
        },
        "ampa_adapter" => NotificationSource::AmpaAdapter {
            install_id: r,
            adapter: String::new(),
        },
        "infrastructure" => NotificationSource::Infrastructure { component: r },
        "external_service" => NotificationSource::ExternalService { token_name: r },
        other => {
            return Err(StoreError::UnknownEnum {
                column: "notifications.source_kind",
                value: other.to_string(),
            });
        }
    })
}

/// One `notifications` row as its columns hold it, independent of the database
/// it came from, so SQLite and PostgreSQL decode through one function.
pub(crate) struct RawNotification {
    pub(crate) id: String,
    pub(crate) org_id: String,
    pub(crate) recipient_kind: String,
    pub(crate) recipient_id: String,
    pub(crate) kind: String,
    pub(crate) urgency: String,
    pub(crate) source_kind: String,
    pub(crate) source_ref: Option<String>,
    pub(crate) payload: Vec<u8>,
    pub(crate) expect_response: bool,
    pub(crate) response_schema: Option<Vec<u8>>,
    pub(crate) state: String,
    pub(crate) correlation_id: Option<String>,
    pub(crate) idempotency_key: Option<String>,
    pub(crate) trust: String,
    pub(crate) created_at: String,
    pub(crate) expires_at: Option<String>,
    pub(crate) completed_at: Option<String>,
}

impl RawNotification {
    pub(crate) fn into_notification(self) -> Result<Notification, StoreError> {
        let id = Uuid::parse_str(&self.id)
            .map_err(|e| StoreError::Blob(format!("invalid notification id in DB: {e}")))?;
        let recipient = recipient_from_db(&self.recipient_kind, &self.recipient_id)?;
        let kind =
            notification_kind_from_str(&self.kind).ok_or_else(|| StoreError::UnknownEnum {
                column: "notifications.kind",
                value: self.kind.clone(),
            })?;
        let urgency = urgency_from_str(&self.urgency).ok_or_else(|| StoreError::UnknownEnum {
            column: "notifications.urgency",
            value: self.urgency.clone(),
        })?;
        let source = source_from_db(&self.source_kind, self.source_ref.as_deref())?;
        let payload: NotificationPayload = serde_json::from_slice(&self.payload)
            .map_err(|e| StoreError::Blob(format!("payload: {e}")))?;
        let response_schema = match &self.response_schema {
            Some(b) => Some(
                serde_json::from_slice::<serde_json::Value>(b)
                    .map_err(|e| StoreError::Blob(format!("response_schema: {e}")))?,
            ),
            None => None,
        };
        let state =
            NotificationState::from_str_db(&self.state).ok_or_else(|| StoreError::UnknownEnum {
                column: "notifications.state",
                value: self.state.clone(),
            })?;
        // An unknown value is an error, not a default: silently reading an
        // unrecognized label as `substrate` would be the exact
        // trust-laundering the field exists to prevent.
        let trust = Trust::from_str_db(&self.trust).ok_or_else(|| StoreError::UnknownEnum {
            column: "notifications.trust",
            value: self.trust.clone(),
        })?;
        let created_at = parse_rfc3339(&self.created_at, "created_at")?;
        let expires_at =
            self.expires_at.as_deref().map(|s| parse_rfc3339(s, "expires_at")).transpose()?;
        let completed_at = self
            .completed_at
            .as_deref()
            .map(|s| parse_rfc3339(s, "completed_at"))
            .transpose()?;
        Ok(Notification {
            id,
            org_id: self.org_id,
            recipient,
            kind,
            urgency,
            source,
            trust,
            payload,
            expect_response: self.expect_response,
            response_schema,
            state,
            created_at,
            expires_at,
            completed_at,
            correlation_id: self.correlation_id,
            idempotency_key: self.idempotency_key,
        })
    }
}

fn row_to_notification(row: &sqlx::sqlite::SqliteRow) -> Result<Notification, StoreError> {
    let expect_response: i64 = row.get("expect_response");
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
        expect_response: expect_response != 0,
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

/// One `notification_deliveries` row as its columns hold it (see
/// [`RawNotification`]).
pub(crate) struct RawDelivery {
    pub(crate) id: String,
    pub(crate) notification_id: String,
    pub(crate) sink_id: String,
    pub(crate) state: String,
    pub(crate) attempts: i64,
    pub(crate) last_attempt_at: Option<String>,
    pub(crate) last_error: Option<String>,
    pub(crate) external_ref: Option<String>,
    pub(crate) delivered_at: Option<String>,
    pub(crate) responded_at: Option<String>,
    pub(crate) response_payload: Option<Vec<u8>>,
}

impl RawDelivery {
    pub(crate) fn into_delivery(self) -> Result<Delivery, StoreError> {
        let id = Uuid::parse_str(&self.id)
            .map_err(|e| StoreError::Blob(format!("invalid delivery id in DB: {e}")))?;
        let notification_id = Uuid::parse_str(&self.notification_id)
            .map_err(|e| StoreError::Blob(format!("invalid notification_id in DB: {e}")))?;
        let state =
            DeliveryState::from_str_db(&self.state).ok_or_else(|| StoreError::UnknownEnum {
                column: "notification_deliveries.state",
                value: self.state.clone(),
            })?;
        let ts = |value: &Option<String>, col: &str| {
            value.as_deref().map(|s| parse_rfc3339(s, col)).transpose()
        };
        let response_payload = match &self.response_payload {
            Some(b) => Some(
                serde_json::from_slice::<ResponsePayload>(b)
                    .map_err(|e| StoreError::Blob(format!("response_payload: {e}")))?,
            ),
            None => None,
        };
        Ok(Delivery {
            id,
            notification_id,
            sink_id: self.sink_id,
            state,
            attempts: self.attempts as u32,
            last_attempt_at: ts(&self.last_attempt_at, "last_attempt_at")?,
            last_error: self.last_error,
            external_ref: self.external_ref,
            delivered_at: ts(&self.delivered_at, "delivered_at")?,
            responded_at: ts(&self.responded_at, "responded_at")?,
            response_payload,
        })
    }
}

fn row_to_delivery(row: &sqlx::sqlite::SqliteRow) -> Result<Delivery, StoreError> {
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

/// The BLOB columns of a route, JSON-encoded, as both backends store them.
pub(crate) struct RouteBlobs {
    pub(crate) match_filter: Vec<u8>,
    pub(crate) sink_config: Vec<u8>,
    pub(crate) failover: Option<Vec<u8>>,
}

pub(crate) fn encode_route_blobs(route: &NotificationRoute) -> Result<RouteBlobs, StoreError> {
    let blob = |e: serde_json::Error| StoreError::Blob(e.to_string());
    Ok(RouteBlobs {
        match_filter: serde_json::to_vec(&route.match_filter).map_err(blob)?,
        sink_config: serde_json::to_vec(&route.sink_config).map_err(blob)?,
        failover: route.failover.as_ref().map(serde_json::to_vec).transpose().map_err(blob)?,
    })
}

/// One `notification_routes` row as its columns hold it, independent of the
/// database it came from, so SQLite and PostgreSQL decode through one function.
pub(crate) struct RawRoute {
    pub(crate) id: String,
    pub(crate) org_id: String,
    pub(crate) owner_scope: String,
    pub(crate) owner_id: String,
    pub(crate) name: Option<String>,
    pub(crate) match_filter: Vec<u8>,
    pub(crate) sink_kind: String,
    pub(crate) sink_config: Vec<u8>,
    pub(crate) priority: i64,
    pub(crate) fanout: String,
    pub(crate) failover: Option<Vec<u8>>,
    pub(crate) enabled: bool,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

impl RawRoute {
    pub(crate) fn into_route(self) -> Result<NotificationRoute, StoreError> {
        let id = Uuid::parse_str(&self.id)
            .map_err(|e| StoreError::Blob(format!("invalid route id in DB: {e}")))?;
        let owner_scope = OwnerScope::from_str_db(&self.owner_scope)
            .ok_or_else(|| StoreError::UnknownOwnerScope(self.owner_scope.clone()))?;
        let match_filter: MatchFilter = serde_json::from_slice(&self.match_filter)
            .map_err(|e| StoreError::Blob(format!("match_filter: {e}")))?;
        let sink_kind = SinkKind::from_db_string(&self.sink_kind)
            .ok_or_else(|| StoreError::UnknownSinkKind(self.sink_kind.clone()))?;
        let sink_config: serde_json::Value = serde_json::from_slice(&self.sink_config)
            .map_err(|e| StoreError::Blob(format!("sink_config: {e}")))?;
        let fanout = FanoutMode::from_db_string(&self.fanout)
            .ok_or_else(|| StoreError::UnknownFanout(self.fanout.clone()))?;
        let failover = match self.failover {
            Some(b) => Some(
                serde_json::from_slice::<FailoverChain>(&b)
                    .map_err(|e| StoreError::Blob(format!("failover: {e}")))?,
            ),
            None => None,
        };
        Ok(NotificationRoute {
            id,
            org_id: self.org_id,
            owner_scope,
            owner_id: self.owner_id,
            name: self.name,
            match_filter,
            sink_kind,
            sink_config,
            priority: self.priority as i32,
            fanout,
            failover,
            enabled: self.enabled,
            created_at: parse_rfc3339(&self.created_at, "created_at")?,
            updated_at: parse_rfc3339(&self.updated_at, "updated_at")?,
        })
    }
}

fn row_to_route(row: &sqlx::sqlite::SqliteRow) -> Result<NotificationRoute, StoreError> {
    let enabled_int: i64 = row.get("enabled");
    RawRoute {
        id: row.get("id"),
        org_id: row.get("org_id"),
        owner_scope: row.get("owner_scope"),
        owner_id: row.get("owner_id"),
        name: row.get("name"),
        match_filter: row.get("match_filter"),
        sink_kind: row.get("sink_kind"),
        sink_config: row.get("sink_config"),
        priority: row.get("priority"),
        fanout: row.get("fanout"),
        failover: row.get("failover"),
        enabled: enabled_int != 0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
    .into_route()
}

fn parse_rfc3339(s: &str, col: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| StoreError::Blob(format!("invalid {col} in DB: {e}")))
}

// ============================================================================
// Tests — round-trip through SQLite
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        FanoutMode, MatchFilter, NewNotificationRoute, NotificationKind, NotificationKindMatcher,
        NotificationRoutePatch, OwnerScope, SinkKind, Urgency,
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tempfile::TempDir;

    /// Spin up a fresh sqlite file-backed pool + run migrations.  Avoid
    /// `:memory:` per the project-wide rule (see WhatsApp M2).
    async fn fresh_store() -> (NotificationStore, TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("nr.sqlite");
        let url = format!("sqlite:{}", path.display());
        let options = SqliteConnectOptions::from_str(&url).expect("parse").create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("pool");
        let store = NotificationStore::new(pool);
        store.run_migrations().await.expect("migrate");
        (store, tmp)
    }

    fn sample_new_route() -> NewNotificationRoute {
        NewNotificationRoute {
            owner_scope: OwnerScope::User,
            owner_id: "user-1".to_string(),
            name: Some("draft approvals → inbox".to_string()),
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    NotificationKind::DraftApproval,
                ])),
                urgency_min: Some(Urgency::Medium),
                ..Default::default()
            },
            sink_kind: SinkKind::WebUiInbox,
            sink_config: serde_json::json!({"max_unread_badge": 99}),
            priority: 100,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
        }
    }

    #[tokio::test]
    async fn create_and_get_route_round_trip() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("tenant-A", sample_new_route()).await.expect("create");
        assert_eq!(created.org_id, "tenant-A");
        let fetched = store.get_route("tenant-A", created.id).await.expect("get");
        assert_eq!(fetched, created, "round-trip should be byte-equal");
    }

    #[tokio::test]
    async fn list_routes_filters_by_tenant() {
        let (store, _tmp) = fresh_store().await;
        let _a = store.create_route("tenant-A", sample_new_route()).await.expect("a");
        let _b = store.create_route("tenant-B", sample_new_route()).await.expect("b");
        let a_routes =
            store.list_routes("tenant-A", &ListRoutesFilter::default()).await.expect("list");
        assert_eq!(a_routes.len(), 1);
        let b_routes =
            store.list_routes("tenant-B", &ListRoutesFilter::default()).await.expect("list");
        assert_eq!(b_routes.len(), 1);
        assert_ne!(a_routes[0].id, b_routes[0].id);
    }

    #[tokio::test]
    async fn list_routes_filter_by_scope_owner_enabled() {
        let (store, _tmp) = fresh_store().await;
        let mut r1 = sample_new_route();
        r1.owner_scope = OwnerScope::User;
        r1.owner_id = "user-1".to_string();
        store.create_route("t", r1).await.expect("r1");

        let mut r2 = sample_new_route();
        r2.owner_scope = OwnerScope::Tenant;
        r2.owner_id = "t".to_string();
        store.create_route("t", r2).await.expect("r2");

        let mut r3 = sample_new_route();
        r3.owner_scope = OwnerScope::User;
        r3.owner_id = "user-2".to_string();
        r3.enabled = false;
        store.create_route("t", r3).await.expect("r3");

        let only_user = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    owner_scope: Some(OwnerScope::User),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(only_user.len(), 2);

        let only_user1 = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    owner_scope: Some(OwnerScope::User),
                    owner_id: Some("user-1".to_string()),
                    enabled: None,
                },
            )
            .await
            .expect("list");
        assert_eq!(only_user1.len(), 1);

        let only_enabled = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(only_enabled.len(), 2);

        let only_disabled = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(only_disabled.len(), 1);
        assert_eq!(only_disabled[0].owner_id, "user-2");
    }

    #[tokio::test]
    async fn update_route_applies_partial_patch() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("t", sample_new_route()).await.expect("create");
        let patch = NotificationRoutePatch {
            name: Some(Some("renamed".to_string())),
            priority: Some(500),
            enabled: Some(false),
            ..Default::default()
        };
        let updated = store.update_route("t", created.id, patch).await.expect("update");
        assert_eq!(updated.name.as_deref(), Some("renamed"));
        assert_eq!(updated.priority, 500);
        assert!(!updated.enabled);
        // Untouched fields preserved.
        assert_eq!(updated.match_filter, created.match_filter);
        assert_eq!(updated.sink_kind, created.sink_kind);
        // updated_at should advance.
        assert!(updated.updated_at >= created.updated_at);
    }

    #[tokio::test]
    async fn update_route_can_clear_name_and_failover() {
        let (store, _tmp) = fresh_store().await;
        let mut body = sample_new_route();
        body.failover = Some(FailoverChain {
            timeout_secs: 60,
            next_route_id: Uuid::now_v7(),
            max_escalations: 2,
        });
        let created = store.create_route("t", body).await.expect("create");
        assert!(created.failover.is_some());
        let patch = NotificationRoutePatch {
            name: Some(None),
            failover: Some(None),
            ..Default::default()
        };
        let updated = store.update_route("t", created.id, patch).await.expect("update");
        assert!(updated.name.is_none());
        assert!(updated.failover.is_none());
    }

    #[tokio::test]
    async fn delete_route_then_404() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("t", sample_new_route()).await.expect("create");
        store.delete_route("t", created.id).await.expect("delete");
        let err = store.get_route("t", created.id).await.unwrap_err();
        assert!(matches!(err, StoreError::RouteNotFound(_)));
    }

    #[tokio::test]
    async fn cross_tenant_get_returns_tenant_mismatch() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("tenant-A", sample_new_route()).await.expect("create");
        let err = store.get_route("tenant-B", created.id).await.unwrap_err();
        assert!(matches!(err, StoreError::RouteTenantMismatch(_)));
    }

    #[tokio::test]
    async fn cross_tenant_update_and_delete_return_tenant_mismatch() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("tenant-A", sample_new_route()).await.expect("create");
        let err = store
            .update_route(
                "tenant-B",
                created.id,
                NotificationRoutePatch {
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::RouteTenantMismatch(_)));

        let err = store.delete_route("tenant-B", created.id).await.unwrap_err();
        assert!(matches!(err, StoreError::RouteTenantMismatch(_)));
    }

    #[tokio::test]
    async fn list_routes_orders_by_priority_desc_then_created_asc() {
        let (store, _tmp) = fresh_store().await;
        let mut low = sample_new_route();
        low.priority = 10;
        let mut high = sample_new_route();
        high.priority = 100;
        let mut mid = sample_new_route();
        mid.priority = 50;
        let _ = store.create_route("t", low).await.expect("a");
        let _ = store.create_route("t", high).await.expect("b");
        let _ = store.create_route("t", mid).await.expect("c");
        let listed = store.list_routes("t", &ListRoutesFilter::default()).await.expect("list");
        assert_eq!(listed.len(), 3);
        let p: Vec<i32> = listed.iter().map(|r| r.priority).collect();
        assert_eq!(p, vec![100, 50, 10]);
    }

    fn notification_of_kind(kind: NotificationKind) -> crate::model::NewNotification {
        crate::model::NewNotification {
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind,
            urgency: Urgency::Medium,
            source: crate::model::NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: crate::model::NotificationPayload {
                title: "row".to_string(),
                body: None,
                body_format: crate::model::ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            expires_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    /// `open_only` leaves out exactly the terminal states, before the limit.
    #[tokio::test]
    async fn list_notifications_open_only_skips_terminal_rows_before_the_limit() {
        for state in [
            NotificationState::Pending,
            NotificationState::Routing,
            NotificationState::Delivering,
            NotificationState::AwaitingResponse,
            NotificationState::Completed,
            NotificationState::Failed,
            NotificationState::Expired,
            NotificationState::Retracted,
        ] {
            assert_eq!(
                TERMINAL_NOTIFICATION_STATES.contains(&state),
                state.is_terminal(),
                "{state:?}"
            );
        }
        let (store, _tmp) = fresh_store().await;
        let recipient = NotificationRecipient::User("user-1".to_string());
        let open = store
            .create_notification(
                "t",
                &notification_of_kind(NotificationKind::AutomationCaptcha),
            )
            .await
            .expect("open row");
        for state in TERMINAL_NOTIFICATION_STATES {
            tokio::time::sleep(Duration::from_millis(2)).await;
            let row = store
                .create_notification(
                    "t",
                    &notification_of_kind(NotificationKind::AutomationCaptcha),
                )
                .await
                .expect("row");
            store.update_notification_state("t", row.id, state).await.expect("state");
        }
        let listed = store
            .list_notifications(
                "t",
                &recipient,
                &ListNotificationsFilters {
                    open_only: true,
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(
            listed.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![open.id]
        );
    }

    /// Regression: the kind filter used to run in Rust after the SQL `LIMIT`,
    /// so a page of newer rows of other kinds hid every matching row (a
    /// browser handoff behind newer task notifications listed as nothing).
    #[tokio::test]
    async fn list_notifications_applies_the_kind_filter_before_the_limit() {
        let (store, _tmp) = fresh_store().await;
        let recipient = NotificationRecipient::User("user-1".to_string());
        let older = store
            .create_notification(
                "t",
                &notification_of_kind(NotificationKind::AutomationCaptcha),
            )
            .await
            .expect("handoff row");
        for _ in 0..5 {
            // `created_at` orders the listing; keep the newer rows strictly newer.
            tokio::time::sleep(Duration::from_millis(2)).await;
            store
                .create_notification("t", &notification_of_kind(NotificationKind::TaskCompletion))
                .await
                .expect("other row");
        }
        let any_of = store
            .list_notifications(
                "t",
                &recipient,
                &ListNotificationsFilters {
                    kind: Some(NotificationKindMatcher::AnyOf(vec![
                        NotificationKind::AutomationCaptcha,
                    ])),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .expect("list any-of");
        assert_eq!(
            any_of.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![older.id]
        );

        let none_of = store
            .list_notifications(
                "t",
                &recipient,
                &ListNotificationsFilters {
                    kind: Some(NotificationKindMatcher::NoneOf(vec![
                        NotificationKind::TaskCompletion,
                    ])),
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .await
            .expect("list none-of");
        assert_eq!(
            none_of.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![older.id]
        );

        let empty_any_of = store
            .list_notifications(
                "t",
                &recipient,
                &ListNotificationsFilters {
                    kind: Some(NotificationKindMatcher::AnyOf(vec![])),
                    ..Default::default()
                },
            )
            .await
            .expect("list empty any-of");
        assert!(empty_any_of.is_empty());
        let empty_none_of = store
            .list_notifications(
                "t",
                &recipient,
                &ListNotificationsFilters {
                    kind: Some(NotificationKindMatcher::NoneOf(vec![])),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .await
            .expect("list empty none-of");
        assert_eq!(empty_none_of.len(), 3);
    }

    /// HF11: a store over ONE pooled connection, so the connection an update
    /// used is the one the next acquire gets. Rollback journal (not WAL), so a
    /// reader's shared lock makes a COMMIT fail with `SQLITE_BUSY`.
    async fn one_connection_store() -> (NotificationStore, SqlitePool, TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("nr.sqlite");
        let options = SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))
            .expect("parse")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete)
            .busy_timeout(Duration::from_millis(200));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("pool");
        let store = NotificationStore::new(pool.clone());
        store.run_migrations().await.expect("migrate");
        (store, pool, tmp)
    }

    /// Whether the pool's connection is free of an open transaction: a new
    /// `BEGIN IMMEDIATE` on it succeeds.
    async fn pooled_connection_has_no_open_transaction(pool: &SqlitePool) -> Result<(), String> {
        let mut conn = tokio::time::timeout(Duration::from_secs(5), pool.acquire())
            .await
            .map_err(|_| "the pool's connection was not returned".to_string())?
            .map_err(|e| format!("acquire: {e}"))?;
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("the pooled connection is still in a transaction: {e}"))?;
        sqlx::query("ROLLBACK").execute(&mut *conn).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// HF11 (1): a `COMMIT` that fails (`SQLITE_BUSY`: a reader holds the
    /// shared lock) leaves no transaction open on the pooled connection.
    #[tokio::test]
    async fn a_failed_commit_leaves_no_open_transaction_on_the_pooled_connection() {
        let (store, pool, tmp) = one_connection_store().await;
        let notif = store
            .create_notification("t", &notification_of_kind(NotificationKind::TaskCompletion))
            .await
            .expect("create");

        use sqlx::ConnectOptions as _;
        let reader_options = SqliteConnectOptions::from_str(&format!(
            "sqlite:{}",
            tmp.path().join("nr.sqlite").display()
        ))
        .expect("parse")
        .busy_timeout(Duration::from_millis(200));
        let mut reader = reader_options.connect().await.expect("reader");
        sqlx::query("BEGIN").execute(&mut reader).await.expect("begin reader");
        let _: i64 = sqlx::query_scalar("SELECT count(*) FROM notifications")
            .fetch_one(&mut reader)
            .await
            .expect("the reader takes the shared lock");

        let written = store.set_payload_extra("t", notif.id, "k", serde_json::json!("v")).await;
        assert!(
            written.is_err(),
            "the COMMIT must fail while the reader holds its lock"
        );

        // While the reader still holds its lock: the old code returned the
        // connection with the failed COMMIT's transaction open (writers wait
        // on it); HF11 rolled it back.
        pooled_connection_has_no_open_transaction(&pool)
            .await
            .expect("no open transaction while the reader holds its lock");

        sqlx::query("COMMIT").execute(&mut reader).await.expect("the reader ends");
        pooled_connection_has_no_open_transaction(&pool)
            .await
            .expect("no open transaction");
    }

    /// HF11 (2): an update dropped between `BEGIN IMMEDIATE` and `COMMIT`
    /// (here by a panic inside the transaction, which drops the future as a
    /// cancellation does) leaves no transaction open on the pooled connection.
    #[tokio::test]
    async fn an_update_dropped_mid_transaction_leaves_no_open_transaction() {
        let (store, pool, _tmp) = one_connection_store().await;
        let notif = store
            .create_notification("t", &notification_of_kind(NotificationKind::TaskCompletion))
            .await
            .expect("create");

        let dropped = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .update_payload_extras("t", notif.id, |_| {
                        panic!("dropped between BEGIN IMMEDIATE and COMMIT")
                    })
                    .await
            }
        })
        .await;
        assert!(
            dropped.is_err(),
            "the update's future was dropped mid-transaction"
        );

        pooled_connection_has_no_open_transaction(&pool)
            .await
            .expect("no open transaction");
        store
            .set_payload_extra("t", notif.id, "k", serde_json::json!("v"))
            .await
            .expect("a later update commits");
    }

    // ---- Choosing the delivery an acknowledgement or a response lands on ----
    //
    // `move_picked_delivery_from` is given a read of the deliveries taken
    // before another writer made the chosen one terminal: the read an
    // acknowledgement or a response makes when the router fails that
    // delivery, or the reaper expires it, before the move is written.

    /// A notification with an open delivery on each of `sinks`, all in
    /// `delivering`, and the deliveries as read then.
    async fn notification_delivering_to(
        store: &NotificationStore,
        sinks: &[&str],
    ) -> (NotificationId, Vec<Delivery>) {
        let notif = store
            .create_notification(
                "t",
                &notification_of_kind(NotificationKind::ErrorEscalation),
            )
            .await
            .expect("create");
        for sink in sinks {
            let delivery = store.create_delivery(notif.id, sink).await.expect("delivery");
            assert_eq!(
                store
                    .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
                    .await
                    .expect("delivering"),
                DeliveryTransition::Applied
            );
        }
        let deliveries = store.list_deliveries(notif.id).await.expect("list");
        assert_eq!(deliveries.len(), sinks.len());
        (notif.id, deliveries)
    }

    /// A move given time to loop for ever (a terminal delivery chosen again and
    /// again) fails the test instead of hanging it.
    async fn move_picked_from(
        store: &NotificationStore,
        stale: Vec<Delivery>,
        id: NotificationId,
        to: DeliveryState,
        response: Option<&ResponsePayload>,
        sink_id_hint: Option<&str>,
    ) -> Option<Delivery> {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            store.move_picked_delivery_from(stale, id, to, response, sink_id_hint),
        )
        .await
        .expect("the move ends: a refused delivery is not chosen again")
        .expect("move")
    }

    /// The delivery chosen from the stale read went terminal: the move is
    /// refused there and made on the other open delivery instead, and the
    /// terminal one keeps its state.
    #[tokio::test]
    async fn a_chosen_delivery_that_went_terminal_is_passed_over_for_the_next() {
        let (store, _tmp) = fresh_store().await;
        let (id, stale) = notification_delivering_to(&store, &["push", "webui_inbox"]).await;
        let chosen =
            pick_delivery(&stale, DeliveryState::Acknowledged, None).expect("an open delivery");
        let other = stale.iter().find(|d| d.id != chosen.id).expect("a second delivery").clone();
        assert_eq!(
            store
                .update_delivery_state(chosen.id, DeliveryState::Failed, None)
                .await
                .expect("fail"),
            DeliveryTransition::Applied
        );

        let moved =
            move_picked_from(&store, stale, id, DeliveryState::Acknowledged, None, None).await;

        assert_eq!(
            moved.map(|d| d.id),
            Some(other.id),
            "the other delivery takes the move"
        );
        assert_eq!(
            store.get_delivery(chosen.id).await.expect("chosen").state,
            DeliveryState::Failed,
            "the delivery that went terminal keeps its state"
        );
        assert_eq!(
            store.get_delivery(other.id).await.expect("other").state,
            DeliveryState::Acknowledged
        );
    }

    /// With no delivery left that can take the move there is nothing to
    /// return and nothing is written, for an acknowledgement and for a
    /// response alike.
    #[tokio::test]
    async fn a_move_with_no_delivery_left_to_take_it_writes_nothing() {
        let (store, _tmp) = fresh_store().await;
        let (id, stale) = notification_delivering_to(&store, &["push"]).await;
        assert_eq!(
            store
                .update_delivery_state(stale[0].id, DeliveryState::Failed, None)
                .await
                .expect("fail"),
            DeliveryTransition::Applied
        );
        let failed = store.get_delivery(stale[0].id).await.expect("failed");
        let response = ResponsePayload::Selection {
            choice_id: "stop".to_string(),
        };

        for (to, response) in [
            (DeliveryState::Acknowledged, None),
            (DeliveryState::Responded, Some(&response)),
        ] {
            for hint in [None, Some("push")] {
                let moved = move_picked_from(&store, stale.clone(), id, to, response, hint).await;
                assert_eq!(moved, None, "{to:?} with hint {hint:?}");
            }
        }
        assert_eq!(
            store.get_delivery(failed.id).await.expect("after"),
            failed,
            "the failed delivery is left as it is"
        );
    }

    /// A hinted move stays on the hinted sink's deliveries, as the choice
    /// always has: when the one it chose went terminal and that sink has no
    /// other, nothing is written, not even on another sink's open delivery.
    #[tokio::test]
    async fn a_hinted_move_is_not_made_on_another_sinks_delivery() {
        let (store, _tmp) = fresh_store().await;
        let (id, stale) = notification_delivering_to(&store, &["push", "webui_inbox"]).await;
        let push = stale.iter().find(|d| d.sink_id == "push").expect("push").clone();
        let inbox = stale.iter().find(|d| d.sink_id == "webui_inbox").expect("inbox").clone();
        assert_eq!(
            store
                .update_delivery_state(push.id, DeliveryState::Expired, None)
                .await
                .expect("expire"),
            DeliveryTransition::Applied
        );

        let moved = move_picked_from(
            &store,
            stale,
            id,
            DeliveryState::Acknowledged,
            None,
            Some("push"),
        )
        .await;

        assert_eq!(moved, None);
        assert_eq!(
            store.get_delivery(push.id).await.expect("push").state,
            DeliveryState::Expired
        );
        assert_eq!(
            store.get_delivery(inbox.id).await.expect("inbox").state,
            DeliveryState::Delivering,
            "the other sink's delivery is not moved"
        );
    }

    /// A delivery of notification `id` on `sink`, in `state`, as
    /// `pick_delivery` reads it.
    fn delivery_in(id: NotificationId, sink: &str, state: DeliveryState) -> Delivery {
        Delivery {
            id: Uuid::now_v7(),
            notification_id: id,
            sink_id: sink.to_string(),
            state,
            attempts: 1,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        }
    }

    /// Without a hint, a response is recorded on an acknowledged delivery
    /// when no delivered or open one is left (a notification that expects a
    /// response keeps waiting for it once acknowledged), and only then; an
    /// acknowledgement never takes an acknowledged delivery, and no move takes
    /// a delivery whose terminal state it is not allowed from.
    #[test]
    fn a_response_without_a_hint_falls_back_to_an_acknowledged_delivery() {
        use DeliveryState::*;
        let id = Uuid::now_v7();
        let acknowledged = delivery_in(id, "webui_inbox", Acknowledged);
        let failed = delivery_in(id, "push", Failed);
        let left = [failed.clone(), acknowledged.clone()];
        assert_eq!(
            pick_delivery(&left, Responded, None).map(|d| d.id),
            Some(acknowledged.id),
            "the response is recorded on the acknowledged delivery"
        );
        assert_eq!(
            pick_delivery(&left, Acknowledged, None),
            None,
            "an acknowledged delivery is not acknowledged again"
        );

        for open_state in [Pending, Delivering, Delivered] {
            let open = delivery_in(id, "push", open_state);
            let deliveries = [acknowledged.clone(), open.clone()];
            assert_eq!(
                pick_delivery(&deliveries, Responded, None).map(|d| d.id),
                Some(open.id),
                "a {open_state:?} delivery is still chosen before an acknowledged one"
            );
        }

        for state in [Responded, Failed, Superseded, Expired] {
            let alone = [delivery_in(id, "webui_inbox", state)];
            assert_eq!(pick_delivery(&alone, Responded, None), None, "{state:?}");
            assert_eq!(pick_delivery(&alone, Acknowledged, None), None, "{state:?}");
        }
    }
}
