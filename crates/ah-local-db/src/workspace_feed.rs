// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workspace event feed (`specs/Coordinator-Agent.md` § "What it is fed";
//! campaign milestone EP17).
//!
//! One **workspace-ordered log** (`workspace_feed_events`) that session events
//! and commit-derived events are appended to, each with its class, its kind,
//! the artifact it names and the time the substrate observed it, plus a
//! **durable consumption checkpoint per subscriber**
//! (`workspace_feed_checkpoints`): a subscriber acknowledges a prefix of the
//! log, and after a restart it is handed exactly the events above its
//! checkpoint ([`WorkspaceFeedStore::unacknowledged`]).
//!
//! # Ordering and exactly-once
//!
//! `seq` is allocated per workspace as `MAX(seq) + 1` **after** the appending
//! transaction holds the workspace's append lock ([`lock_workspace`]): a
//! transaction-scoped advisory lock on PostgreSQL, the database writer lock on
//! SQLite. The lock is held until commit, so a reader can never observe event
//! `n + 1` and later see `n` appear behind its checkpoint — which a global
//! sequence would allow under concurrent PostgreSQL writers.
//!
//! Every event names the fact it records in `dedup_key` (one session event,
//! one commit, one change a commit derived), unique per workspace. A producer
//! that replays a fact after a crash, a restart or a race with another replica
//! inserts nothing ([`FeedAppendOutcome::Duplicate`]).
//!
//! # The organization is part of every key
//!
//! A workspace's log, checkpoints and producer state are keyed by its
//! organization *and* its identity (migration
//! `20261015000004_workspace_feed_org_keys`), and every read and write here
//! names both. On hosted PostgreSQL the forced tenant floor already binds a
//! signed request to its own organization's rows; the organization in the key
//! makes sure a row that another organization writes under the same
//! `workspace_uid` lives in that organization's key space, so it can neither
//! take a position or a dedup key this workspace needs nor reveal by a
//! conflict whether one exists, and a login that sees several organizations
//! (SQLite, the hosted background login) never mixes their rows.
//!
//! # Producers
//!
//! * The **session producer** is [`mirror_session_event`], called by every
//!   writer of `session_events` inside the transaction that records the
//!   session event, so the lifecycle events the server records reach the log
//!   atomically with the session's own stream. [`record_session_notification`]
//!   mirrors the notification channel's session kinds.
//! * The **commit producer** (in `ah-rest-server`) keeps its state here: the
//!   repositories it took a baseline of and the last tip it recorded per
//!   branch ([`WorkspaceFeedStore::record_ref_update`] moves a tip and appends
//!   the ref update's events in one transaction, guarded by the tip it
//!   expected).

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{AnyPool, Row};

use crate::db_time::{conn_is_postgres, db_now_conn};
use crate::dialect::portable_conn;

/// Namespace of the per-workspace append lock's advisory-lock key.
const APPEND_LOCK_NAMESPACE: &str = "ah:workspace-feed:";

/// The class of a feed event (`specs/Coordinator-Agent.md` § "What it is fed").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeedClass {
    /// Session lifecycle and the notification channel's session kinds.
    Session,
    /// Commits, merges and branch updates on tracked branches.
    VersionControl,
    /// A file appearing in or disappearing from `issues/`.
    Issue,
    /// Milestone status transitions and `:executive_summary:` changes.
    Plan,
    /// Glossary entries and specs added.
    Decision,
}

impl FeedClass {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            FeedClass::Session => "session",
            FeedClass::VersionControl => "version-control",
            FeedClass::Issue => "issue",
            FeedClass::Plan => "plan",
            FeedClass::Decision => "decision",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "session" => FeedClass::Session,
            "version-control" => FeedClass::VersionControl,
            "issue" => FeedClass::Issue,
            "plan" => FeedClass::Plan,
            "decision" => FeedClass::Decision,
            _ => return None,
        })
    }
}

/// Event kinds the substrate's producers append. The kind is free text in the
/// schema (an Extension may later add its own); these are the ones EP17 defines.
pub mod kinds {
    /// The session's first live process started.
    pub const SESSION_STARTED: &str = "session.started";
    /// The session requested input and parked.
    pub const SESSION_AWAITING_INPUT: &str = "session.awaiting_input";
    /// A delivered message took the session out of its park.
    pub const SESSION_RESUMED: &str = "session.resumed";
    /// The session ended; the payload carries its outcome.
    pub const SESSION_ENDED: &str = "session.ended";
    /// A commit with at most one parent became reachable from a tracked branch.
    pub const COMMIT: &str = "commit";
    /// A merge commit (two or more parents) became reachable.
    pub const MERGE: &str = "merge";
    /// A tracked branch appeared.
    pub const BRANCH_CREATED: &str = "branch.created";
    /// A tracked branch moved (a push); `forced` in the payload when the old
    /// tip is not an ancestor of the new one.
    pub const BRANCH_ADVANCED: &str = "branch.advanced";
    /// A tracked branch disappeared.
    pub const BRANCH_DELETED: &str = "branch.deleted";
    /// A file was added under `issues/`.
    pub const ISSUE_OPENED: &str = "issue.opened";
    /// A file under `issues/` was deleted (closing an issue deletes its file).
    pub const ISSUE_CLOSED: &str = "issue.closed";
    /// A milestone's `:status:` changed.
    pub const MILESTONE_STATUS: &str = "milestone.status";
    /// A milestone file's `:executive_summary:` changed.
    pub const EXECUTIVE_SUMMARY: &str = "plan.executive_summary";
    /// An entry was added to `specs/Glossary.md`.
    pub const GLOSSARY_ENTRY: &str = "glossary.entry";
    /// A file was added under `specs/`.
    pub const SPEC_ADDED: &str = "spec.added";
}

/// `session_events.kind` of the lifecycle events the session producer
/// mirrors, with the feed kind each becomes. The session kinds are the
/// `type` tags of `ah_rest_api_contract::SessionEvent`'s lifecycle variants
/// (`specs/Session-Lifecycle.md` § "Session Lifecycle Events").
pub const SESSION_LIFECYCLE_KINDS: [(&str, &str); 4] = [
    ("session_started", kinds::SESSION_STARTED),
    ("session_awaiting_input", kinds::SESSION_AWAITING_INPUT),
    ("session_resumed", kinds::SESSION_RESUMED),
    ("session_ended", kinds::SESSION_ENDED),
];

/// The artifact an event names. Every field is optional because each class
/// names a different subset (a session event names a session; a commit names
/// a repository and a SHA; a plan event a path and possibly a milestone).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedArtifact {
    /// The session.
    pub session_id: Option<String>,
    /// The repository, by the identifier its workspace declares it under.
    pub repository: Option<String>,
    /// The branch (`main`, not `refs/heads/main`).
    pub ref_name: Option<String>,
    /// The commit.
    pub commit_sha: Option<String>,
    /// A repository-relative path.
    pub path: Option<String>,
    /// A milestone ID (`EP17`).
    pub milestone_id: Option<String>,
}

/// An event to append.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFeedEvent {
    /// Its class.
    pub class: FeedClass,
    /// Its kind (see [`kinds`]).
    pub kind: String,
    /// What it names.
    pub artifact: FeedArtifact,
    /// Kind-specific detail.
    pub payload: Option<serde_json::Value>,
    /// The fact it records; unique per workspace.
    pub dedup_key: String,
    /// When the substrate observed it; `None` means "now", in database time.
    pub observed_at: Option<String>,
}

/// An event of the log.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedEvent {
    /// The workspace (`ws_<ULID>`).
    pub workspace_uid: String,
    /// Its position in the workspace's log, from 1.
    pub seq: i64,
    /// The owning organization.
    pub org_id: String,
    /// Its class.
    pub class: FeedClass,
    /// Its kind.
    pub kind: String,
    /// What it names.
    pub artifact: FeedArtifact,
    /// Kind-specific detail (JSON).
    pub payload: Option<serde_json::Value>,
    /// The fact it records.
    pub dedup_key: String,
    /// When the substrate observed it.
    pub observed_at: String,
}

/// What appending one event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedAppendOutcome {
    /// Appended at this position.
    Appended(i64),
    /// The fact was already recorded; nothing was appended.
    Duplicate,
}

impl FeedAppendOutcome {
    /// The position, when appended.
    pub fn seq(self) -> Option<i64> {
        match self {
            FeedAppendOutcome::Appended(seq) => Some(seq),
            FeedAppendOutcome::Duplicate => None,
        }
    }
}

/// What [`WorkspaceFeedStore::record_ref_update`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefUpdateOutcome {
    /// The tip moved and the events were appended (or found already recorded).
    Applied(Vec<FeedAppendOutcome>),
    /// The stored tip was not the one expected — another sweep recorded this
    /// update first. Nothing was written.
    Stale,
}

/// One tracked branch's tip moving, as [`WorkspaceFeedStore::record_ref_update`]
/// records it. `None` is "absent": a creation expects `None`, a deletion
/// moves to `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefMove<'a> {
    /// The repository, by its identifier in the workspace.
    pub repository: &'a str,
    /// The branch.
    pub ref_name: &'a str,
    /// The tip the producer last recorded.
    pub expected: Option<&'a str>,
    /// The tip it observed now.
    pub new: Option<&'a str>,
}

/// Errors of the feed store.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceFeedError {
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    /// A payload could not be (de)serialised.
    #[error("payload: {0}")]
    Json(#[from] serde_json::Error),
    /// The request is invalid (an empty key, an acknowledgement past the head).
    #[error("{0}")]
    Invalid(String),
    /// A stored row is not one this code wrote.
    #[error("malformed feed row: {0}")]
    Malformed(String),
    /// The session a session event names is not visible to the transaction
    /// that recorded the event (on hosted PostgreSQL: not signed for the
    /// session's organization).
    #[error(
        "session {0} is not visible to this transaction; on hosted PostgreSQL its \
         event must be appended in the session organization's signed tenant transaction"
    )]
    SessionNotVisible(String),
}

/// Result alias.
pub type WorkspaceFeedResult<T> = std::result::Result<T, WorkspaceFeedError>;

/// Take the workspace's append lock on the caller's transaction connection.
///
/// * PostgreSQL: a transaction-scoped advisory lock keyed by the workspace,
///   released at commit or rollback. `seq` is read after it is granted, so
///   under READ COMMITTED the read sees the previous holder's committed rows.
/// * SQLite: a write that matches no row, which takes the database writer
///   lock before anything is read. A deferred transaction that read first
///   could not later be promoted to a writer after a concurrent commit
///   (`SQLITE_BUSY_SNAPSHOT`, which the busy timeout cannot wait out). When
///   the caller's transaction already wrote (the session producer runs after
///   the `session_events` insert), it already holds that lock and this is a
///   no-op.
pub async fn lock_workspace(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    workspace_uid: &str,
) -> Result<(), sqlx::Error> {
    if conn_is_postgres(conn) {
        // The organization is part of the key, as it is of every feed key
        // (migration `20261015000004_workspace_feed_org_keys`): another
        // organization naming this workspace identity contends for its own
        // lock, never for this one. A collision of the hashed key would only
        // serialize two appenders that need not wait for each other.
        sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))")
            .bind(format!("{APPEND_LOCK_NAMESPACE}{org_id}:{workspace_uid}"))
            .execute(&mut *conn)
            .await?;
    } else {
        sqlx::query("UPDATE workspace_feed_events SET seq = seq WHERE 1 = 0")
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Append `events` to `workspace_uid`'s log on the caller's transaction,
/// taking the workspace's append lock first. Each event is appended at the
/// next position unless its `dedup_key` is already recorded. The rows are
/// durable once the caller commits.
pub async fn append_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    workspace_uid: &str,
    events: &[NewFeedEvent],
) -> WorkspaceFeedResult<Vec<FeedAppendOutcome>> {
    if workspace_uid.is_empty() {
        return Err(WorkspaceFeedError::Invalid(
            "a feed event needs a workspace".into(),
        ));
    }
    for event in events {
        if event.dedup_key.is_empty() || event.kind.is_empty() {
            return Err(WorkspaceFeedError::Invalid(
                "a feed event needs a kind and a dedup key".into(),
            ));
        }
    }
    if events.is_empty() {
        return Ok(Vec::new());
    }
    lock_workspace(conn, org_id, workspace_uid).await?;
    let now = db_now_conn(conn).await?;
    let head_sql = portable_conn(
        conn,
        "SELECT COALESCE(MAX(seq), 0) AS head FROM workspace_feed_events \
         WHERE org_id = ? AND workspace_uid = ?",
    );
    let mut head: i64 = sqlx::query(&head_sql)
        .bind(org_id)
        .bind(workspace_uid)
        .fetch_one(&mut *conn)
        .await?
        .try_get("head")?;
    // `ON CONFLICT` names the dedup key only, so a primary-key collision (which
    // the lock rules out) would surface as an error instead of being swallowed.
    let insert_sql = portable_conn(
        conn,
        "INSERT INTO workspace_feed_events \
         (workspace_uid, seq, org_id, class, kind, session_id, repository, ref_name, \
          commit_sha, path, milestone_id, payload, dedup_key, observed_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (org_id, workspace_uid, dedup_key) DO NOTHING",
    );
    let mut outcomes = Vec::with_capacity(events.len());
    for event in events {
        let payload = event.payload.as_ref().map(serde_json::to_string).transpose()?;
        let seq = head + 1;
        let inserted = sqlx::query(&insert_sql)
            .bind(workspace_uid)
            .bind(seq)
            .bind(org_id)
            .bind(event.class.as_str())
            .bind(&event.kind)
            .bind(event.artifact.session_id.as_deref())
            .bind(event.artifact.repository.as_deref())
            .bind(event.artifact.ref_name.as_deref())
            .bind(event.artifact.commit_sha.as_deref())
            .bind(event.artifact.path.as_deref())
            .bind(event.artifact.milestone_id.as_deref())
            .bind(payload)
            .bind(&event.dedup_key)
            .bind(event.observed_at.as_deref().unwrap_or(&now))
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if inserted == 1 {
            head = seq;
            outcomes.push(FeedAppendOutcome::Appended(seq));
        } else {
            outcomes.push(FeedAppendOutcome::Duplicate);
        }
    }
    Ok(outcomes)
}

/// What [`mirror_session_event`] did with one session event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMirrorOutcome {
    /// The kind is not a lifecycle kind; the feed does not carry it.
    NotLifecycle,
    /// The session records no workspace (neither its own `workspace_uid` nor
    /// its task's), so it has no workspace log to reach.
    NoWorkspace,
    /// Appended at this position, or already recorded under the event's key.
    Recorded(FeedAppendOutcome),
    /// The lifecycle event could not be mirrored. The savepoint was rolled
    /// back, so the session's own event is still recorded, and the failure
    /// was logged at error level with the session, the position and the kind.
    Failed(String),
}

/// **The session producer.** Mirror one just-recorded `session_events` row
/// into its workspace's log, on the transaction that recorded it, so the two
/// commit together.
///
/// Only the lifecycle kinds of [`SESSION_LIFECYCLE_KINDS`] are mirrored; every
/// other kind returns at once. A session that records no workspace (neither
/// its own `workspace_uid` nor its task's) has no workspace log to reach and
/// is skipped. The dedup key is the session event's identity
/// (`session-event:<session>:<seq>`), so a session event is mirrored once.
///
/// The mirror runs in a savepoint: if it fails — a database role that may
/// write `session_events` but not the feed, say — the savepoint is rolled
/// back, the failure is logged at error level and returned as
/// [`SessionMirrorOutcome::Failed`], and the session's own event is still
/// recorded. The session's stream is the source of truth; the feed is derived
/// from it and must never be the reason a session event is lost.
///
/// A session row the transaction cannot see is such a failure, never a
/// silent skip. The session event was recorded for a session, so its row
/// exists; not seeing it means the transaction lacks the authority to read
/// it. On hosted PostgreSQL that is a request-login append outside the
/// session organization's signed tenant transaction, whose forced row-level
/// security hides every session (`SessionEventStore::for_database` is the
/// signed path).
///
/// Called by `SessionEventStore::append`/`append_fenced` and by the session
/// delivery journal's history projections — every writer of `session_events`.
pub async fn mirror_session_event(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    seq: i64,
    kind: &str,
    payload: Option<&str>,
    created_at: &str,
) -> Result<SessionMirrorOutcome, sqlx::Error> {
    let Some((_, feed_kind)) = SESSION_LIFECYCLE_KINDS.iter().find(|(stored, _)| *stored == kind)
    else {
        return Ok(SessionMirrorOutcome::NotLifecycle);
    };
    // `begin` on a connection inside a transaction opens a savepoint.
    let mut savepoint = sqlx::Connection::begin(&mut *conn).await?;
    match mirror_lifecycle_event(
        &mut savepoint,
        session_id,
        seq,
        feed_kind,
        payload,
        created_at,
    )
    .await
    {
        Ok(outcome) => {
            savepoint.commit().await?;
            Ok(outcome)
        }
        Err(error) => {
            savepoint.rollback().await?;
            let error = error.to_string();
            tracing::error!(
                session_id,
                seq,
                kind,
                "workspace feed: the session event was recorded but not mirrored: {error}"
            );
            Ok(SessionMirrorOutcome::Failed(error))
        }
    }
}

async fn mirror_lifecycle_event(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    seq: i64,
    feed_kind: &str,
    payload: Option<&str>,
    created_at: &str,
) -> WorkspaceFeedResult<SessionMirrorOutcome> {
    let scope_sql = portable_conn(
        conn,
        "SELECT CAST(s.org_id AS TEXT) AS org_id, \
                COALESCE(s.workspace_uid, t.workspace_uid) AS workspace_uid \
         FROM sessions s LEFT JOIN tasks t ON t.id = s.task_id \
         WHERE s.id = ?",
    );
    let Some(row) = sqlx::query(&scope_sql).bind(session_id).fetch_optional(&mut *conn).await?
    else {
        return Err(WorkspaceFeedError::SessionNotVisible(
            session_id.to_string(),
        ));
    };
    let org_id: String = row.try_get("org_id")?;
    let Some(workspace_uid) = row.try_get::<Option<String>, _>("workspace_uid")? else {
        return Ok(SessionMirrorOutcome::NoWorkspace);
    };
    // The lifecycle payload is the serialized `SessionEvent`; keep its fields
    // (the outcome of an end, the deliverer of a resume, the request of a
    // park, the timestamp) and drop the `type` tag, which the feed kind says.
    let detail = payload
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .map(|mut value| {
            if let Some(object) = value.as_object_mut() {
                object.remove("type");
            }
            value
        });
    let event = NewFeedEvent {
        class: FeedClass::Session,
        kind: feed_kind.to_string(),
        artifact: FeedArtifact {
            session_id: Some(session_id.to_string()),
            ..FeedArtifact::default()
        },
        payload: detail,
        dedup_key: format!("session-event:{session_id}:{seq}"),
        observed_at: Some(created_at.to_string()),
    };
    let outcome = append_on(conn, &org_id, &workspace_uid, std::slice::from_ref(&event)).await?;
    let outcome = outcome.into_iter().next().ok_or_else(|| {
        WorkspaceFeedError::Malformed("an append of one event reported no outcome".into())
    })?;
    Ok(SessionMirrorOutcome::Recorded(outcome))
}

/// A notification-channel event about a session, to mirror into the feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNotification<'a> {
    /// The organization of the queue.
    pub org_id: &'a str,
    /// The session whose queue received it.
    pub recipient_session: &'a str,
    /// Its id in that queue.
    pub event_id: u64,
    /// Its dotted kind (`session.finished`, `session.slow`).
    pub kind: &'a str,
    /// The one-line summary the channel carries.
    pub summary: &'a str,
    /// The subject the notification is about (the run or session), when known.
    pub subject: Option<&'a str>,
    /// When the channel recorded it.
    pub observed_at: &'a str,
}

/// Mirror a notification-channel event of a `session.*` kind into the log of
/// the recipient session's workspace. Kinds outside `session.` and sessions
/// without a workspace are skipped (`Ok(None)`). The dedup key is the queue
/// entry's identity, so republishing the same entry appends nothing.
pub async fn record_session_notification(
    pool: &AnyPool,
    notification: &SessionNotification<'_>,
) -> WorkspaceFeedResult<Option<FeedAppendOutcome>> {
    if !notification.kind.starts_with("session.") {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    let scope_sql = portable_conn(
        &mut tx,
        "SELECT COALESCE(s.workspace_uid, t.workspace_uid) AS workspace_uid \
         FROM sessions s LEFT JOIN tasks t ON t.id = s.task_id \
         WHERE s.id = ?",
    );
    let workspace_uid: Option<String> = sqlx::query(&scope_sql)
        .bind(notification.recipient_session)
        .fetch_optional(&mut *tx)
        .await?
        .map(|row| row.try_get::<Option<String>, _>("workspace_uid"))
        .transpose()?
        .flatten();
    let Some(workspace_uid) = workspace_uid else {
        return Ok(None);
    };
    let event = NewFeedEvent {
        class: FeedClass::Session,
        kind: notification.kind.to_string(),
        artifact: FeedArtifact {
            session_id: Some(
                notification.subject.unwrap_or(notification.recipient_session).to_string(),
            ),
            ..FeedArtifact::default()
        },
        payload: Some(serde_json::json!({
            "summary": notification.summary,
            "recipient_session": notification.recipient_session,
        })),
        dedup_key: format!(
            "notification:{}:{}:{}",
            notification.org_id, notification.recipient_session, notification.event_id
        ),
        observed_at: Some(notification.observed_at.to_string()),
    };
    let outcome = append_on(&mut tx, notification.org_id, &workspace_uid, &[event]).await?;
    tx.commit().await?;
    Ok(outcome.into_iter().next())
}

fn row_to_event(row: &sqlx::any::AnyRow) -> WorkspaceFeedResult<FeedEvent> {
    let class: String = row.try_get("class")?;
    let payload: Option<String> = row.try_get("payload")?;
    Ok(FeedEvent {
        workspace_uid: row.try_get("workspace_uid")?,
        seq: row.try_get("seq")?,
        org_id: row.try_get("org_id")?,
        class: FeedClass::parse(&class)
            .ok_or_else(|| WorkspaceFeedError::Malformed(format!("unknown class {class:?}")))?,
        kind: row.try_get("kind")?,
        artifact: FeedArtifact {
            session_id: row.try_get("session_id")?,
            repository: row.try_get("repository")?,
            ref_name: row.try_get("ref_name")?,
            commit_sha: row.try_get("commit_sha")?,
            path: row.try_get("path")?,
            milestone_id: row.try_get("milestone_id")?,
        },
        payload: payload.as_deref().map(serde_json::from_str).transpose()?,
        dedup_key: row.try_get("dedup_key")?,
        observed_at: row.try_get("observed_at")?,
    })
}

const EVENT_COLUMNS: &str = "workspace_uid, seq, org_id, class, kind, session_id, repository, \
                             ref_name, commit_sha, path, milestone_id, payload, dedup_key, \
                             observed_at";

/// The feed over one database pool.
#[derive(Clone, Copy)]
pub struct WorkspaceFeedStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> WorkspaceFeedStore<'a> {
    /// The store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Append `events` in a transaction of their own (see [`append_on`]).
    pub async fn append(
        &self,
        org_id: &str,
        workspace_uid: &str,
        events: &[NewFeedEvent],
    ) -> WorkspaceFeedResult<Vec<FeedAppendOutcome>> {
        let mut tx = self.pool.begin().await?;
        let outcomes = append_on(&mut tx, org_id, workspace_uid, events).await?;
        tx.commit().await?;
        Ok(outcomes)
    }

    /// The position of the workspace's newest event, 0 when the log is empty.
    pub async fn head(&self, org_id: &str, workspace_uid: &str) -> WorkspaceFeedResult<i64> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT COALESCE(MAX(seq), 0) AS head FROM workspace_feed_events \
             WHERE org_id = ? AND workspace_uid = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(workspace_uid)
            .fetch_one(&mut *conn)
            .await?
            .try_get("head")?)
    }

    /// Up to `limit` events after position `after`, oldest first.
    pub async fn read_after(
        &self,
        org_id: &str,
        workspace_uid: &str,
        after: i64,
        limit: i64,
    ) -> WorkspaceFeedResult<Vec<FeedEvent>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {EVENT_COLUMNS} FROM workspace_feed_events \
                 WHERE org_id = ? AND workspace_uid = ? AND seq > ? ORDER BY seq ASC LIMIT ?"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(workspace_uid)
            .bind(after)
            .bind(limit.max(0))
            .fetch_all(&mut *conn)
            .await?;
        rows.iter().map(row_to_event).collect()
    }

    /// The subscriber's checkpoint: the highest position it acknowledged, 0
    /// when it never acknowledged anything.
    pub async fn checkpoint(
        &self,
        org_id: &str,
        workspace_uid: &str,
        subscriber_id: &str,
    ) -> WorkspaceFeedResult<i64> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT acked_seq FROM workspace_feed_checkpoints \
             WHERE org_id = ? AND workspace_uid = ? AND subscriber_id = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(workspace_uid)
            .bind(subscriber_id)
            .fetch_optional(&mut *conn)
            .await?
            .map(|row| row.try_get::<i64, _>("acked_seq"))
            .transpose()?
            .unwrap_or(0))
    }

    /// The events the subscriber has not acknowledged, oldest first, at most
    /// `limit` of them: what delivery replays after a restart.
    pub async fn unacknowledged(
        &self,
        org_id: &str,
        workspace_uid: &str,
        subscriber_id: &str,
        limit: i64,
    ) -> WorkspaceFeedResult<Vec<FeedEvent>> {
        let checkpoint = self.checkpoint(org_id, workspace_uid, subscriber_id).await?;
        self.read_after(org_id, workspace_uid, checkpoint, limit).await
    }

    /// Acknowledge every event up to and including `seq` for the subscriber,
    /// and answer its checkpoint afterwards.
    ///
    /// The checkpoint only moves forward: acknowledging a position at or below
    /// it changes nothing (a redelivered batch acknowledged twice is
    /// harmless). Acknowledging past the log's head is refused, because it
    /// would silently skip events not yet appended.
    pub async fn acknowledge(
        &self,
        org_id: &str,
        workspace_uid: &str,
        subscriber_id: &str,
        seq: i64,
    ) -> WorkspaceFeedResult<i64> {
        if subscriber_id.is_empty() {
            return Err(WorkspaceFeedError::Invalid(
                "a subscriber needs an id".into(),
            ));
        }
        if seq < 0 {
            return Err(WorkspaceFeedError::Invalid(format!(
                "cannot acknowledge position {seq}"
            )));
        }
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let head_sql = portable_conn(
            &mut tx,
            "SELECT COALESCE(MAX(seq), 0) AS head FROM workspace_feed_events \
             WHERE org_id = ? AND workspace_uid = ?",
        );
        let head: i64 = sqlx::query(&head_sql)
            .bind(org_id)
            .bind(workspace_uid)
            .fetch_one(&mut *tx)
            .await?
            .try_get("head")?;
        if seq > head {
            return Err(WorkspaceFeedError::Invalid(format!(
                "cannot acknowledge position {seq} of workspace {workspace_uid}: its log ends at \
                 {head}"
            )));
        }
        let upsert = portable_conn(
            &mut tx,
            "INSERT INTO workspace_feed_checkpoints \
             (workspace_uid, subscriber_id, org_id, acked_seq, updated_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, workspace_uid, subscriber_id) DO UPDATE SET \
               acked_seq = CASE WHEN workspace_feed_checkpoints.acked_seq < excluded.acked_seq \
                                THEN excluded.acked_seq \
                                ELSE workspace_feed_checkpoints.acked_seq END, \
               updated_at = excluded.updated_at",
        );
        sqlx::query(&upsert)
            .bind(workspace_uid)
            .bind(subscriber_id)
            .bind(org_id)
            .bind(seq)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.checkpoint(org_id, workspace_uid, subscriber_id).await
    }

    /// Which of `keys` are already recorded in the workspace's log.
    pub async fn recorded_keys(
        &self,
        org_id: &str,
        workspace_uid: &str,
        keys: &[String],
    ) -> WorkspaceFeedResult<HashSet<String>> {
        let mut recorded = HashSet::new();
        let mut conn = self.pool.acquire().await?;
        // Bounded IN lists keep each statement under every backend's
        // parameter limit.
        for chunk in keys.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable_conn(
                &mut conn,
                &format!(
                    "SELECT dedup_key FROM workspace_feed_events \
                     WHERE org_id = ? AND workspace_uid = ? AND dedup_key IN ({placeholders})"
                ),
            );
            let mut query = sqlx::query(&sql).bind(org_id).bind(workspace_uid);
            for key in chunk {
                query = query.bind(key);
            }
            for row in query.fetch_all(&mut *conn).await? {
                recorded.insert(row.try_get::<String, _>("dedup_key")?);
            }
        }
        Ok(recorded)
    }

    /// Whether the commit producer has taken a baseline of the repository.
    pub async fn is_baselined(
        &self,
        org_id: &str,
        workspace_uid: &str,
        repository: &str,
    ) -> WorkspaceFeedResult<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT 1 AS present FROM workspace_feed_repositories \
             WHERE org_id = ? AND workspace_uid = ? AND repository = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(workspace_uid)
            .bind(repository)
            .fetch_optional(&mut *conn)
            .await?
            .is_some())
    }

    /// The tips last recorded for the repository's tracked branches.
    pub async fn ref_tips(
        &self,
        org_id: &str,
        workspace_uid: &str,
        repository: &str,
    ) -> WorkspaceFeedResult<BTreeMap<String, String>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT ref_name, commit_sha FROM workspace_feed_refs \
             WHERE org_id = ? AND workspace_uid = ? AND repository = ?",
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(workspace_uid)
            .bind(repository)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter()
            .map(|row| Ok((row.try_get("ref_name")?, row.try_get("commit_sha")?)))
            .collect()
    }

    /// Record the repository's baseline: the tips of its tracked branches when
    /// the producer first observed it. Nothing is appended to the log — the
    /// history that was already there when the repository was enrolled is not
    /// news. Answers `false` when another sweep took the baseline first.
    pub async fn record_baseline(
        &self,
        org_id: &str,
        workspace_uid: &str,
        repository: &str,
        url: &str,
        tips: &BTreeMap<String, String>,
    ) -> WorkspaceFeedResult<bool> {
        let mut tx = self.pool.begin().await?;
        lock_workspace(&mut tx, org_id, workspace_uid).await?;
        let now = db_now_conn(&mut tx).await?;
        let insert_repository = portable_conn(
            &mut tx,
            "INSERT INTO workspace_feed_repositories \
             (workspace_uid, repository, org_id, url, baselined_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, workspace_uid, repository) DO NOTHING",
        );
        let inserted = sqlx::query(&insert_repository)
            .bind(workspace_uid)
            .bind(repository)
            .bind(org_id)
            .bind(url)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if inserted == 0 {
            return Ok(false);
        }
        let insert_ref = portable_conn(
            &mut tx,
            "INSERT INTO workspace_feed_refs \
             (workspace_uid, repository, ref_name, org_id, commit_sha, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        );
        for (ref_name, commit) in tips {
            sqlx::query(&insert_ref)
                .bind(workspace_uid)
                .bind(repository)
                .bind(ref_name)
                .bind(org_id)
                .bind(commit)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Move one tracked branch's recorded tip from `expected` to `new` (`None`
    /// is "absent": a creation expects `None`, a deletion moves to `None`) and
    /// append the update's `events` — its newly reachable commits, what they
    /// derive and the ref event — in one transaction.
    ///
    /// The tip is compared under the workspace's append lock: if it is not
    /// `expected`, another sweep recorded this update already and nothing is
    /// written ([`RefUpdateOutcome::Stale`]). A crash before the commit leaves
    /// both the tip and the log unchanged, so the next sweep records the same
    /// update once.
    pub async fn record_ref_update(
        &self,
        org_id: &str,
        workspace_uid: &str,
        update: &RefMove<'_>,
        events: &[NewFeedEvent],
    ) -> WorkspaceFeedResult<RefUpdateOutcome> {
        let RefMove {
            repository,
            ref_name,
            expected,
            new,
        } = *update;
        let mut tx = self.pool.begin().await?;
        lock_workspace(&mut tx, org_id, workspace_uid).await?;
        let current_sql = portable_conn(
            &mut tx,
            "SELECT commit_sha FROM workspace_feed_refs \
             WHERE org_id = ? AND workspace_uid = ? AND repository = ? AND ref_name = ?",
        );
        let current: Option<String> = sqlx::query(&current_sql)
            .bind(org_id)
            .bind(workspace_uid)
            .bind(repository)
            .bind(ref_name)
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| row.try_get("commit_sha"))
            .transpose()?;
        if current.as_deref() != expected {
            return Ok(RefUpdateOutcome::Stale);
        }
        let now = db_now_conn(&mut tx).await?;
        match new {
            Some(commit) => {
                let upsert = portable_conn(
                    &mut tx,
                    "INSERT INTO workspace_feed_refs \
                     (workspace_uid, repository, ref_name, org_id, commit_sha, updated_at) \
                     VALUES (?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (org_id, workspace_uid, repository, ref_name) DO UPDATE SET \
                       commit_sha = excluded.commit_sha, updated_at = excluded.updated_at",
                );
                sqlx::query(&upsert)
                    .bind(workspace_uid)
                    .bind(repository)
                    .bind(ref_name)
                    .bind(org_id)
                    .bind(commit)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {
                let delete = portable_conn(
                    &mut tx,
                    "DELETE FROM workspace_feed_refs \
                     WHERE org_id = ? AND workspace_uid = ? AND repository = ? AND ref_name = ?",
                );
                sqlx::query(&delete)
                    .bind(org_id)
                    .bind(workspace_uid)
                    .bind(repository)
                    .bind(ref_name)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        let outcomes = append_on(&mut tx, org_id, workspace_uid, events).await?;
        tx.commit().await?;
        Ok(RefUpdateOutcome::Applied(outcomes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    fn event(kind: &str, key: &str) -> NewFeedEvent {
        NewFeedEvent {
            class: FeedClass::VersionControl,
            kind: kind.to_string(),
            artifact: FeedArtifact {
                commit_sha: Some("abc".into()),
                ..FeedArtifact::default()
            },
            payload: Some(serde_json::json!({"n": 1})),
            dedup_key: key.to_string(),
            observed_at: None,
        }
    }

    #[tokio::test]
    async fn duplicates_take_no_position_and_workspaces_are_ordered_independently() {
        let db = Database::open_in_memory().await.expect("db");
        let store = WorkspaceFeedStore::new(db.pool());
        let first = store
            .append(
                "org",
                "ws_A",
                &[
                    event("commit", "c1"),
                    event("commit", "c1"),
                    event("commit", "c2"),
                ],
            )
            .await
            .expect("append");
        assert_eq!(
            first,
            vec![
                FeedAppendOutcome::Appended(1),
                FeedAppendOutcome::Duplicate,
                FeedAppendOutcome::Appended(2)
            ]
        );
        let other = store.append("org", "ws_B", &[event("commit", "c1")]).await.expect("append");
        assert_eq!(other, vec![FeedAppendOutcome::Appended(1)]);
        let read = store.read_after("org", "ws_A", 0, 10).await.expect("read");
        assert_eq!(read.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(read[0].payload, Some(serde_json::json!({"n": 1})));
    }

    #[tokio::test]
    async fn acknowledging_past_the_head_is_refused_and_checkpoints_never_move_back() {
        let db = Database::open_in_memory().await.expect("db");
        let store = WorkspaceFeedStore::new(db.pool());
        store
            .append(
                "org",
                "ws_A",
                &[event("commit", "c1"), event("commit", "c2")],
            )
            .await
            .unwrap();
        assert!(matches!(
            store.acknowledge("org", "ws_A", "sub", 3).await,
            Err(WorkspaceFeedError::Invalid(_))
        ));
        assert_eq!(store.acknowledge("org", "ws_A", "sub", 2).await.unwrap(), 2);
        assert_eq!(store.acknowledge("org", "ws_A", "sub", 1).await.unwrap(), 2);
        assert!(store.unacknowledged("org", "ws_A", "sub", 10).await.unwrap().is_empty());
    }

    const MOVE: RefMove<'static> = RefMove {
        repository: "repo",
        ref_name: "main",
        expected: Some("a"),
        new: Some("b"),
    };

    #[tokio::test]
    async fn a_stale_ref_update_writes_nothing() {
        let db = Database::open_in_memory().await.expect("db");
        let store = WorkspaceFeedStore::new(db.pool());
        let mut tips = BTreeMap::new();
        tips.insert("main".to_string(), "a".to_string());
        assert!(store.record_baseline("org", "ws_A", "repo", "url", &tips).await.unwrap());
        assert!(!store.record_baseline("org", "ws_A", "repo", "url", &tips).await.unwrap());
        let applied = store
            .record_ref_update("org", "ws_A", &MOVE, &[event("branch.advanced", "r1")])
            .await
            .unwrap();
        assert_eq!(
            applied,
            RefUpdateOutcome::Applied(vec![FeedAppendOutcome::Appended(1)])
        );
        let stale = store
            .record_ref_update("org", "ws_A", &MOVE, &[event("branch.advanced", "r2")])
            .await
            .unwrap();
        assert_eq!(stale, RefUpdateOutcome::Stale);
        assert_eq!(store.head("org", "ws_A").await.unwrap(), 1);
        assert_eq!(
            store
                .ref_tips("org", "ws_A", "repo")
                .await
                .unwrap()
                .get("main")
                .map(String::as_str),
            Some("b")
        );
    }
}
